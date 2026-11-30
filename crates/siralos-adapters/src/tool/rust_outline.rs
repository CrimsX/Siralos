//! Shared adapter for the prebuilt Rust source outline component.
//!
//! This is not a general plugin runtime. One prebuilt component is requested
//! by a workspace `[modules]` declaration and authorized by the trusted user
//! configuration's exact `(id, ABI, digest)` approval. The approval is checked
//! before compilation; the compiled component's typed export and linkage are
//! validated once after compilation and before the tool is registered. The
//! model-facing tool reads source through the existing handle-bound workspace
//! reader under the active `ReadPolicy`; the guest only ever receives source
//! text.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use siralos_core::provider::{
    CancellationSignal, ToolDefinition, ToolExecutionResult,
};
use siralos_core::tool::capability::CapabilityId;
use siralos_core::tool::permission::ReadPolicy;
use siralos_core::tool::registry::Tool;
use siralos_core::workspace::bounds::{WORKSPACE_LIMITS, WorkspaceLimits};
use wasmtime::component::{Component, Instance, Linker, TypedFunc};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder, Trap};
use wasmtime_wasi::{
    ResourceTable, WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView,
};

use crate::config::ModuleApproval;
use crate::module::manifest::{
    MAX_COMPONENT_BYTES, load_manifest, load_module_declarations,
    resolve_module_declaration,
};
use crate::workspace::fs::{BoundedFileRead, read_complete_file_bounded};
use crate::workspace::handle_read::read_file_handle_bound;
use crate::workspace::read::{ReadInput, ReadMode, ReadOutcome};

#[allow(missing_docs)]
mod bindings {
    wasmtime::component::bindgen!({
        path: "../../examples/rust-source-outline/wit/rust-source-outline.wit",
        world: "siralos-rust-source-outline",
    });
}

use bindings::exports::siralos::rust_source_outline::outline::{
    DeclarationKind as WitKind, OutlineError as WitError,
    OutlineResult as WitResult, OutlineSuccess as WitSuccess,
};

/// The exact outline ABI version approval is bound to.
pub use crate::module::RUST_OUTLINE_ABI;

/// The model-facing tool name.
pub const RUST_OUTLINE_TOOL_NAME: &str = "rust_outline";

/// The typed interface the activated guest must export.
const OUTLINE_INTERFACE: &str = "siralos:rust-source-outline/outline@0.1.0";

/// The typed function the activated guest must export.
const OUTLINE_FUNCTION: &str = "outline";

/// The guest's declaration output bound.
const MAX_DECLARATIONS: usize = 128;

/// Serialized-result byte bound, pinned to the Module Host default by a test.
const MAX_RESULT_BYTES: usize = 64 * 1024;

/// Memory granted to one guest call.
const MEMORY_LIMIT_BYTES: usize = 64 * 1024 * 1024;

/// Fuel granted to one normal guest call.
const FUEL_LIMIT: u64 = 100_000_000;

/// Complete-source read bound for this tool (UTF-16 units, matching the
/// workspace reader's bound).
const MAX_SOURCE_CHARS: usize = 128 * 1024;

/// One prebuilt outline component requested by a Module declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrebuiltOutline {
    /// The declared module id.
    pub id: String,
    /// Absolute component path inside the workspace.
    pub component: PathBuf,
    /// The requested package digest (hex, without the `sha256:` prefix), to be
    /// matched against the Host approval.
    pub digest: String,
    /// The requested outline ABI version, to be matched against the Host
    /// approval.
    pub abi: String,
    /// The resolved workspace record to carry into the scoped session.
    pub record: crate::module::ModuleRecord,
}

/// Select the requested prebuilt outline component from `[modules.<id>]`.
///
/// The declaration is only the request: it must pin one exact digest, name an
/// outline-ABI manifest, and resolve to a digest-verified component. It is
/// never authorization by itself. Unrelated declarations are ignored; a
/// matching declaration that fails verification is reported.
pub fn select_prebuilt_outline(
    root: &Path,
) -> Result<Option<PrebuiltOutline>, String> {
    let loaded = load_module_declarations(root).map_err(|error| {
        format!("rust_outline module declarations: {error}")
    })?;
    let mut selected = Vec::new();
    for declaration in loaded.declarations {
        let manifest = match load_manifest(root, Path::new(&declaration.path))
        {
            Ok(manifest) => manifest,
            Err(_) => continue,
        };
        if manifest.package().abi().as_str() != RUST_OUTLINE_ABI {
            continue;
        }
        // The declaration pin is only the requested digest, checked against
        // the manifest and component bytes. Authorization is the separate
        // Host-owned approval tuple.
        let Some(requested_digest) = declaration.digest.as_deref() else {
            return Err(
                "rust_outline module must pin its requested digest".to_owned()
            );
        };
        let resolved = resolve_module_declaration(root, &declaration)
            .map_err(|error| {
                format!("rust_outline module rejected (code {})", error.code())
            })?;
        let Some(component) = resolved.manifest.component() else {
            return Err(
                "rust_outline module does not name a component".to_owned()
            );
        };
        selected.push(PrebuiltOutline {
            id: declaration.id,
            component: component.to_path_buf(),
            digest: requested_digest
                .strip_prefix("sha256:")
                .unwrap_or(requested_digest)
                .to_owned(),
            abi: resolved.manifest.package().abi().as_str().to_owned(),
            record: resolved.record.clone(),
        });
    }
    match selected.len() {
        0 => Ok(None),
        1 => Ok(selected.pop()),
        _ => Err("more than one rust_outline module is declared".to_owned()),
    }
}

/// Authorize, validate, and compile one requested prebuilt outline component.
///
/// The Host-owned `approval` must match the requested module id, the outline
/// ABI, and the component's exact SHA-256 before the artifact is compiled or
/// the tool is advertised. A missing or mismatched approval and an artifact
/// whose typed export or linkage does not validate all leave the tool
/// unregistered. A successful activation also returns the resolved
/// workspace-relative `ModuleRecord` for the scoped session's own module view
/// and lock verification.
pub fn activate_prebuilt_outline(
    root: &Path,
    approval: Option<&ModuleApproval>,
    policy: ReadPolicy,
) -> Result<Option<(RustOutlineTool, crate::module::ModuleRecord)>, String> {
    let Some(prebuilt) = select_prebuilt_outline(root)? else {
        return Ok(None);
    };
    let Some(approval) = approval else {
        return Err("rust_outline requires Host approval".to_owned());
    };
    if !approval_matches(approval, &prebuilt) {
        return Err("rust_outline Host approval does not match".to_owned());
    }
    let record = prebuilt.record.clone();
    let tool = RustOutlineTool::from_prebuilt(root, &prebuilt, policy)?;
    Ok(Some((tool, record)))
}

fn approval_matches(
    approval: &ModuleApproval,
    prebuilt: &PrebuiltOutline,
) -> bool {
    approval.id == prebuilt.id
        && approval.abi == prebuilt.abi
        && approval.digest.eq_ignore_ascii_case(&prebuilt.digest)
}

struct State {
    limits: StoreLimits,
    wasi: WasiCtx,
    table: ResourceTable,
}

impl WasiView for State {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView { ctx: &mut self.wasi, table: &mut self.table }
    }
}

/// The shared, session-compiled `rust_outline` Tool.
pub struct RustOutlineTool {
    workspace: cap_std::fs::Dir,
    policy: ReadPolicy,
    limits: WorkspaceLimits,
    engine: Engine,
    component: Component,
    fuel_limit: u64,
    capability: CapabilityId,
    /// Test-only guest-invocation counter; absent from product builds.
    #[cfg(test)]
    guest_calls: std::rc::Rc<std::cell::Cell<usize>>,
}

impl RustOutlineTool {
    /// Validate one authorized prebuilt component and compile it once.
    fn from_prebuilt(
        root: &Path,
        prebuilt: &PrebuiltOutline,
        policy: ReadPolicy,
    ) -> Result<Self, String> {
        Self::from_prebuilt_with_fuel(root, prebuilt, policy, FUEL_LIMIT)
    }

    fn from_prebuilt_with_fuel(
        root: &Path,
        prebuilt: &PrebuiltOutline,
        policy: ReadPolicy,
        fuel_limit: u64,
    ) -> Result<Self, String> {
        if prebuilt.abi != RUST_OUTLINE_ABI {
            return Err("rust_outline ABI is not approved".to_owned());
        }
        let bytes = match read_complete_file_bounded(
            &prebuilt.component,
            MAX_COMPONENT_BYTES,
        ) {
            BoundedFileRead::Complete(bytes) => bytes,
            BoundedFileRead::TooLarge => {
                return Err("rust_outline artifact too large".to_owned());
            }
            BoundedFileRead::NotReadable | BoundedFileRead::IoError(_) => {
                return Err("rust_outline artifact unavailable".to_owned());
            }
        };
        let approved = prebuilt
            .digest
            .strip_prefix("sha256:")
            .unwrap_or(&prebuilt.digest);
        if !approved
            .eq_ignore_ascii_case(&siralos_core::identity::sha256_hex(&bytes))
        {
            return Err("rust_outline artifact digest changed".to_owned());
        }
        let mut config = Config::new();
        config.consume_fuel(true);
        config.wasm_component_model(true);
        let engine = Engine::new(&config)
            .map_err(|_| "rust_outline engine unavailable".to_owned())?;
        let component = Component::from_binary(&engine, &bytes)
            .map_err(|_| "rust_outline artifact invalid".to_owned())?;
        drop(bytes);
        // One activation check for the typed export and linkage the guest
        // must provide; per-call code resolves the same export again because
        // a typed function is store-bound. Activation always uses the normal
        // budget so a deliberately lowered per-call bound still validates.
        validate_outline_export(&engine, &component, FUEL_LIMIT)
            .map_err(|()| "rust_outline artifact incompatible".to_owned())?;
        let workspace = cap_std::fs::Dir::open_ambient_dir(
            root,
            cap_std::ambient_authority(),
        )
        .map_err(|_| "rust_outline workspace unavailable".to_owned())?;
        let mut limits = WORKSPACE_LIMITS;
        limits.max_read_content_chars = MAX_SOURCE_CHARS;
        Ok(Self {
            workspace,
            policy,
            limits,
            engine,
            component,
            fuel_limit,
            capability: CapabilityId::parse("workspace.read")
                .expect("workspace.read is valid"),
            #[cfg(test)]
            guest_calls: std::rc::Rc::new(std::cell::Cell::new(0)),
        })
    }

    /// Invoke the activated guest once on caller-supplied source text.
    ///
    /// This is the staged-known-good verification entry: the caller has
    /// already read and hashed the exact bytes, so no workspace read and no
    /// `ReadPolicy` decision are involved. The model-facing `execute` path is
    /// unchanged and still reads through the handle-bound workspace reader.
    /// The same fuel bound, store limits, result bounds, and trap
    /// classification apply, and exactly one guest call is made.
    #[must_use]
    pub(crate) fn execute_source(&self, source: &str) -> ToolExecutionResult {
        self.invoke(source)
    }

    /// A test-only counter shared with the caller for guest-invocation checks.
    #[cfg(test)]
    pub(crate) fn guest_call_counter(
        &self,
    ) -> std::rc::Rc<std::cell::Cell<usize>> {
        self.guest_calls.clone()
    }

    fn read_source(
        &self,
        path: &str,
        cancellation: CancellationSignal<'_>,
    ) -> Result<String, ToolExecutionResult> {
        if cancellation.is_cancelled() {
            return Err(ToolExecutionResult::Cancelled {
                message: "Reading was cancelled.".to_owned(),
            });
        }
        let outcome = read_file_handle_bound(
            &self.workspace,
            &ReadInput {
                path: path.to_owned(),
                start_line: 1,
                end_line: None,
                mode: ReadMode::Exact,
            },
            &self.limits,
            &self.policy,
        );
        match outcome {
            ReadOutcome::Success { content, truncated, .. } => {
                if truncated {
                    Err(ToolExecutionResult::OutputLimit {
                        message: "rust_outline requires the complete source; the workspace read was truncated"
                            .to_owned(),
                    })
                } else {
                    Ok(content)
                }
            }
            ReadOutcome::InvalidInput { message } => {
                Err(ToolExecutionResult::InvalidInput { message })
            }
            ReadOutcome::Denied { message } => {
                Err(ToolExecutionResult::Denied { message })
            }
            ReadOutcome::Cancelled => Err(ToolExecutionResult::Cancelled {
                message: "Reading was cancelled.".to_owned(),
            }),
            ReadOutcome::Failed { message } => {
                Err(ToolExecutionResult::Failed { message })
            }
            ReadOutcome::Unsupported { reason, .. } => {
                Err(ToolExecutionResult::Unavailable { message: reason })
            }
        }
    }

    fn invoke(&self, source: &str) -> ToolExecutionResult {
        #[cfg(test)]
        self.guest_calls.set(self.guest_calls.get() + 1);
        let linker = match new_linker(&self.engine) {
            Ok(linker) => linker,
            Err(()) => {
                return ToolExecutionResult::Failed {
                    message: "rust_outline unavailable".to_owned(),
                };
            }
        };
        let mut store = match new_store(&self.engine, self.fuel_limit) {
            Ok(store) => store,
            Err(()) => {
                return ToolExecutionResult::OutputLimit {
                    message: "rust_outline resource limit".to_owned(),
                };
            }
        };
        let instance = match linker.instantiate(&mut store, &self.component) {
            Ok(instance) => instance,
            Err(error) => return classify_guest_error(&error),
        };
        let Some(function) = outline_function(&mut store, &instance) else {
            return ToolExecutionResult::Failed {
                message: "rust_outline export unavailable".to_owned(),
            };
        };
        if store.set_fuel(self.fuel_limit).is_err() {
            return ToolExecutionResult::OutputLimit {
                message: "rust_outline resource limit".to_owned(),
            };
        }
        let (result,) = match function.call(&mut store, (source.to_owned(),)) {
            Ok(result) => result,
            Err(error) => return classify_guest_error(&error),
        };
        match result {
            WitResult::Success(success) => bounded_outline_result(success),
            WitResult::Failure(WitError::InvalidRust(_)) => {
                ToolExecutionResult::Failed {
                    message: "invalid Rust source".to_owned(),
                }
            }
            WitResult::Failure(WitError::InputTooLarge(_)) => {
                ToolExecutionResult::OutputLimit {
                    message: "Rust source exceeds the outline input bound"
                        .to_owned(),
                }
            }
        }
    }
}

fn new_linker(engine: &Engine) -> Result<Linker<State>, ()> {
    let mut linker = Linker::new(engine);
    wasmtime_wasi::p2::add_to_linker_sync(&mut linker).map_err(|_| ())?;
    Ok(linker)
}

fn new_store(engine: &Engine, fuel_limit: u64) -> Result<Store<State>, ()> {
    let mut store = Store::new(
        engine,
        State {
            limits: StoreLimitsBuilder::new()
                .memory_size(MEMORY_LIMIT_BYTES)
                .build(),
            wasi: WasiCtxBuilder::new().build(),
            table: ResourceTable::new(),
        },
    );
    store.limiter(|state| &mut state.limits);
    store.set_fuel(fuel_limit).map_err(|_| ())?;
    Ok(store)
}

fn outline_function(
    store: &mut Store<State>,
    instance: &Instance,
) -> Option<TypedFunc<(String,), (WitResult,)>> {
    let (_, interface) =
        instance.get_export(&mut *store, None, OUTLINE_INTERFACE)?;
    let (_, function) = instance.get_export(
        &mut *store,
        Some(&interface),
        OUTLINE_FUNCTION,
    )?;
    instance
        .get_typed_func::<(String,), (WitResult,)>(&mut *store, function)
        .ok()
}

/// Validate the typed export and linkage once, at activation.
fn validate_outline_export(
    engine: &Engine,
    component: &Component,
    fuel_limit: u64,
) -> Result<(), ()> {
    let linker = new_linker(engine)?;
    let mut store = new_store(engine, fuel_limit)?;
    let instance =
        linker.instantiate(&mut store, component).map_err(|_| ())?;
    outline_function(&mut store, &instance).map(|_| ()).ok_or(())
}

/// Bound the guest's success payload before it becomes a tool result.
fn bounded_outline_result(success: WitSuccess) -> ToolExecutionResult {
    if success.declarations.len() > MAX_DECLARATIONS {
        return ToolExecutionResult::OutputLimit {
            message: "rust_outline result exceeds the declaration limit"
                .to_owned(),
        };
    }
    let declarations: Vec<Value> = success
        .declarations
        .into_iter()
        .map(|entry| {
            json!({
                "name": entry.name,
                "kind": kind_label(entry.kind),
            })
        })
        .collect();
    let output = json!({
        "declarations": declarations,
        "truncated": success.truncated,
    });
    match serde_json::to_vec(&output) {
        Ok(bytes) if bytes.len() > MAX_RESULT_BYTES => {
            ToolExecutionResult::OutputLimit {
                message: "rust_outline result exceeds the byte limit"
                    .to_owned(),
            }
        }
        Ok(_) => ToolExecutionResult::Success {
            summary: format!(
                "outlined {} top-level declaration(s)",
                declarations.len()
            ),
            output,
        },
        Err(_) => ToolExecutionResult::Failed {
            message: "rust_outline result unavailable".to_owned(),
        },
    }
}

impl Tool for RustOutlineTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: RUST_OUTLINE_TOOL_NAME.to_owned(),
            description: "Return top-level declaration names and kinds for one workspace Rust source file."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Workspace-relative Rust source path."
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        }
    }

    fn capability(&self) -> &CapabilityId {
        &self.capability
    }

    fn execute(
        &self,
        input: &Value,
        cancellation: CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        let Some(path) = input.get("path").and_then(Value::as_str) else {
            return ToolExecutionResult::InvalidInput {
                message: "rust_outline requires a string path.".to_owned(),
            };
        };
        match self.read_source(path, cancellation) {
            Ok(_) if cancellation.is_cancelled() => {
                ToolExecutionResult::Cancelled {
                    message: "Outlining was cancelled.".to_owned(),
                }
            }
            Ok(source) => self.invoke(&source),
            Err(result) => result,
        }
    }
}

/// Typed Wasmtime trap classification with short provider-safe wording.
fn classify_guest_error(error: &wasmtime::Error) -> ToolExecutionResult {
    if let Some(trap) = error.downcast_ref::<Trap>() {
        return match trap {
            Trap::OutOfFuel => ToolExecutionResult::OutputLimit {
                message: "rust_outline resource limit".to_owned(),
            },
            Trap::MemoryOutOfBounds
            | Trap::StackOverflow
            | Trap::AllocationTooLarge => ToolExecutionResult::OutputLimit {
                message: "rust_outline resource limit".to_owned(),
            },
            _ => ToolExecutionResult::Failed {
                message: "rust_outline failed".to_owned(),
            },
        };
    }
    ToolExecutionResult::Failed { message: "rust_outline failed".to_owned() }
}

fn kind_label(kind: WitKind) -> &'static str {
    match kind {
        WitKind::Function => "function",
        WitKind::Struct => "struct",
        WitKind::EnumDecl => "enum",
        WitKind::Trait => "trait",
        WitKind::TraitAlias => "trait_alias",
        WitKind::TypeAlias => "type_alias",
        WitKind::ConstItem => "const",
        WitKind::StaticItem => "static",
        WitKind::Module => "module",
        WitKind::Union => "union",
        WitKind::Macro => "macro",
        WitKind::ExternCrate => "extern_crate",
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{create_dir_all, remove_dir_all, write};
    use std::path::{Path, PathBuf};

    use siralos_core::provider::ToolExecutionResult;
    use siralos_core::tool::permission::{PermissionRule, ReadPolicy};

    use super::bindings::exports::siralos::rust_source_outline::outline::{
        Declaration, DeclarationKind, OutlineSuccess,
    };
    use super::{
        MAX_DECLARATIONS, MAX_RESULT_BYTES, RUST_OUTLINE_ABI,
        activate_prebuilt_outline, bounded_outline_result,
        select_prebuilt_outline,
    };
    use crate::config::ModuleApproval;

    fn workspace(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "siralos-rust-outline-select-{label}-{}",
            crate::test_support::unique()
        ));
        let _ = remove_dir_all(&root);
        create_dir_all(&root).expect("workspace");
        root
    }

    fn component_digest(bytes: &[u8]) -> String {
        siralos_core::identity::sha256_hex(bytes)
    }

    fn plugin(
        root: &Path,
        id: &str,
        abi: &str,
        bytes: &[u8],
    ) -> (String, String) {
        let folder = format!("plugins/{id}");
        create_dir_all(root.join(&folder)).expect("plugin folder");
        let digest = component_digest(bytes);
        write(
            root.join(&folder).join("module-manifest.toml"),
            format!(
                "id = \"{id}\"\ndigest = \"{digest}\"\nabi = \"{abi}\"\ncomponent = \"{id}.component.wasm\"\n"
            ),
        )
        .expect("manifest");
        write(root.join(&folder).join(format!("{id}.component.wasm")), bytes)
            .expect("component");
        (folder, digest)
    }

    fn declare(root: &Path, folder: &str, digest: &str) {
        write(
            root.join("siralos.toml"),
            format!(
                "[modules.rust-outline]\npath = \"{folder}\"\ndigest = \"sha256:{digest}\"\n"
            ),
        )
        .expect("declarations");
    }

    fn approval(id: &str, abi: &str, digest: &str) -> ModuleApproval {
        ModuleApproval {
            id: id.to_owned(),
            abi: abi.to_owned(),
            digest: digest.to_owned(),
        }
    }

    fn allow_policy() -> ReadPolicy {
        ReadPolicy::new(PermissionRule::Allow, Vec::new())
    }

    fn activation_error(
        result: Result<
            Option<(super::RustOutlineTool, crate::module::ModuleRecord)>,
            String,
        >,
        context: &str,
    ) -> String {
        match result {
            Ok(_) => panic!("{context}: activation unexpectedly succeeded"),
            Err(error) => error,
        }
    }

    #[test]
    fn no_declaration_selects_nothing() {
        let root = workspace("none");
        assert_eq!(select_prebuilt_outline(&root), Ok(None));
        let _ = remove_dir_all(root);
    }

    #[test]
    fn digest_pinned_outline_declaration_is_selected() {
        let root = workspace("selected");
        let bytes = b"prebuilt outline component bytes";
        let (folder, digest) =
            plugin(&root, "rust-outline", RUST_OUTLINE_ABI, bytes);
        write(
            root.join("siralos.toml"),
            format!(
                "[modules.rust-outline]\npath = \"{folder}\"\ndigest = \"sha256:{digest}\"\n"
            ),
        )
        .expect("declarations");
        let selected = select_prebuilt_outline(&root)
            .expect("selection resolves")
            .expect("one module is selected");
        assert_eq!(selected.id, "rust-outline");
        assert_eq!(selected.digest, digest);
        assert_eq!(selected.abi, RUST_OUTLINE_ABI);
        assert_eq!(
            selected.component.file_name().and_then(|name| name.to_str()),
            Some("rust-outline.component.wasm")
        );
        assert!(selected.component.is_file());
        let _ = remove_dir_all(root);
    }

    #[test]
    fn wrong_declared_digest_is_rejected() {
        let root = workspace("wrong-digest");
        let (folder, _) =
            plugin(&root, "rust-outline", RUST_OUTLINE_ABI, b"bytes");
        write(
            root.join("siralos.toml"),
            format!(
                "[modules.rust-outline]\npath = \"{folder}\"\ndigest = \"sha256:{}\"\n",
                "0".repeat(64)
            ),
        )
        .expect("declarations");
        let error = select_prebuilt_outline(&root)
            .expect_err("a wrong pin cannot be approved");
        assert!(error.contains("rust_outline module rejected"), "{error}");
        let _ = remove_dir_all(root);
    }

    #[test]
    fn omitted_digest_pin_is_rejected() {
        let root = workspace("no-pin");
        let (folder, _) =
            plugin(&root, "rust-outline", RUST_OUTLINE_ABI, b"bytes");
        write(
            root.join("siralos.toml"),
            format!("[modules.rust-outline]\npath = \"{folder}\"\n"),
        )
        .expect("declarations");
        let error = select_prebuilt_outline(&root)
            .expect_err("the pin is the approval");
        assert!(error.contains("must pin its requested digest"), "{error}");
        let _ = remove_dir_all(root);
    }

    #[test]
    fn other_abi_modules_are_ignored() {
        let root = workspace("other-abi");
        let (folder, digest) =
            plugin(&root, "other", "siralos:other-abi@1.0.0", b"bytes");
        write(
            root.join("siralos.toml"),
            format!(
                "[modules.other]\npath = \"{folder}\"\ndigest = \"sha256:{digest}\"\n"
            ),
        )
        .expect("declarations");
        assert_eq!(select_prebuilt_outline(&root), Ok(None));
        let _ = remove_dir_all(root);
    }

    #[test]
    fn two_outline_declarations_are_rejected() {
        let root = workspace("two");
        let (first, first_digest) =
            plugin(&root, "outline-a", RUST_OUTLINE_ABI, b"first");
        let (second, second_digest) =
            plugin(&root, "outline-b", RUST_OUTLINE_ABI, b"second");
        write(
            root.join("siralos.toml"),
            format!(
                "[modules.outline-a]\npath = \"{first}\"\ndigest = \"sha256:{first_digest}\"\n\n[modules.outline-b]\npath = \"{second}\"\ndigest = \"sha256:{second_digest}\"\n"
            ),
        )
        .expect("declarations");
        let error = select_prebuilt_outline(&root)
            .expect_err("one prebuilt plugin at most");
        assert!(error.contains("more than one"), "{error}");
        let _ = remove_dir_all(root);
    }

    #[test]
    fn activation_without_approval_stops_before_compilation() {
        // The artifact bytes are deliberately not a component: an approval
        // rejection must arrive before compilation (which would fail
        // differently on these bytes).
        let root = workspace("activation-missing");
        let (folder, digest) = plugin(
            &root,
            "rust-outline",
            RUST_OUTLINE_ABI,
            b"not a component",
        );
        declare(&root, &folder, &digest);

        let missing = activation_error(
            activate_prebuilt_outline(&root, None, allow_policy()),
            "no Host approval",
        );
        assert!(missing.contains("requires Host approval"), "{missing}");

        for wrong in [
            approval("other", RUST_OUTLINE_ABI, &digest),
            approval("rust-outline", "siralos:other-abi@1.0.0", &digest),
            approval("rust-outline", RUST_OUTLINE_ABI, &"0".repeat(64)),
        ] {
            let error = activation_error(
                activate_prebuilt_outline(&root, Some(&wrong), allow_policy()),
                "approval does not match",
            );
            assert!(error.contains("Host approval does not match"), "{error}");
        }
        let _ = remove_dir_all(root);
    }

    #[test]
    fn matching_approval_reaches_artifact_validation() {
        let root = workspace("activation-match");
        let (folder, digest) = plugin(
            &root,
            "rust-outline",
            RUST_OUTLINE_ABI,
            b"not a component",
        );
        declare(&root, &folder, &digest);
        let approved = approval("rust-outline", RUST_OUTLINE_ABI, &digest);
        let error = activation_error(
            activate_prebuilt_outline(&root, Some(&approved), allow_policy()),
            "bytes are not a component",
        );
        assert!(error.contains("artifact invalid"), "{error}");
        let _ = remove_dir_all(root);
    }

    #[test]
    fn approved_component_without_the_typed_export_is_rejected() {
        // A valid empty component: magic, component version, and layer bytes.
        // It has no imports, so instantiation succeeds and only the missing
        // typed export can reject activation. Removing the outline-function
        // lookup from validation would make this test fail.
        let bytes = [0x00, 0x61, 0x73, 0x6d, 0x0d, 0x00, 0x01, 0x00];
        let root = workspace("no-export");
        let (folder, digest) =
            plugin(&root, "rust-outline", RUST_OUTLINE_ABI, &bytes);
        declare(&root, &folder, &digest);
        let approved = approval("rust-outline", RUST_OUTLINE_ABI, &digest);
        let error = activation_error(
            activate_prebuilt_outline(&root, Some(&approved), allow_policy()),
            "the empty component must not export the outline interface",
        );
        assert!(error.contains("artifact incompatible"), "{error}");
        let _ = remove_dir_all(root);
    }

    #[test]
    fn approved_component_with_unresolved_imports_is_rejected() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/domain-conformance/fixtures")
            .join("incompatible-module.component.wasm");
        let bytes = std::fs::read(&fixture).expect("fixture bytes");
        let root = workspace("incompatible");
        let (folder, digest) =
            plugin(&root, "rust-outline", RUST_OUTLINE_ABI, &bytes);
        declare(&root, &folder, &digest);
        let approved = approval("rust-outline", RUST_OUTLINE_ABI, &digest);
        let error = activation_error(
            activate_prebuilt_outline(&root, Some(&approved), allow_policy()),
            "the fixture imports a non-WASI host interface",
        );
        assert!(error.contains("artifact incompatible"), "{error}");
        let _ = remove_dir_all(root);
    }

    #[test]
    fn absent_declaration_selects_nothing_with_an_approval() {
        let root = workspace("activation-absent");
        let approved =
            approval("rust-outline", RUST_OUTLINE_ABI, &"a".repeat(64));
        assert!(
            activate_prebuilt_outline(&root, Some(&approved), allow_policy())
                .expect("selection resolves")
                .is_none()
        );
        let _ = remove_dir_all(root);
    }

    fn outline_success(count: usize, truncated: bool) -> OutlineSuccess {
        OutlineSuccess {
            declarations: (0..count)
                .map(|index| Declaration {
                    name: format!("item{index}"),
                    kind: DeclarationKind::Function,
                })
                .collect(),
            truncated,
        }
    }

    fn outline_success_with_long_names(count: usize) -> OutlineSuccess {
        OutlineSuccess {
            declarations: (0..count)
                .map(|index| Declaration {
                    name: format!("item{index:03}{}", "x".repeat(600)),
                    kind: DeclarationKind::Function,
                })
                .collect(),
            truncated: false,
        }
    }

    #[test]
    fn activation_caps_match_the_module_host_contract() {
        assert_eq!(MAX_DECLARATIONS, 128);
        assert_eq!(
            MAX_RESULT_BYTES,
            crate::module::ModuleHostBounds::default().max_result_bytes
        );
    }

    #[test]
    fn declaration_limit_is_enforced_at_the_adapter() {
        let at_limit =
            bounded_outline_result(outline_success(MAX_DECLARATIONS, false));
        assert!(matches!(at_limit, ToolExecutionResult::Success { .. }));

        let over_limit = bounded_outline_result(outline_success(
            MAX_DECLARATIONS + 1,
            false,
        ));
        let ToolExecutionResult::OutputLimit { message } = over_limit else {
            panic!("over-limit declarations must be refused");
        };
        assert!(message.contains("declaration limit"), "{message}");
    }

    #[test]
    fn result_byte_bound_is_enforced_at_the_adapter() {
        // 128 declarations with 600-character names exceed the real 64 KiB
        // bound, so this exercises the value the tool actually applies.
        let over_bound = bounded_outline_result(
            outline_success_with_long_names(MAX_DECLARATIONS),
        );
        let ToolExecutionResult::OutputLimit { message } = over_bound else {
            panic!("over-bound result must be refused");
        };
        assert!(message.contains("byte limit"), "{message}");

        let within = bounded_outline_result(outline_success(1, true));
        let ToolExecutionResult::Success { output, .. } = within else {
            panic!("bounded result succeeds");
        };
        assert_eq!(output["truncated"], serde_json::json!(true));
    }
}

#[cfg(test)]
pub(crate) use test_support::*;

#[cfg(test)]
mod test_support {
    use super::{PrebuiltOutline, RUST_OUTLINE_ABI, RustOutlineTool};
    use siralos_core::tool::permission::ReadPolicy;

    /// Test-only constructor exposing a low fuel bound for exhaustion rows.
    pub(crate) fn outline_tool_with_fuel(
        root: &std::path::Path,
        component: &std::path::Path,
        digest: &str,
        policy: ReadPolicy,
        fuel_limit: u64,
    ) -> Result<RustOutlineTool, String> {
        let prebuilt = PrebuiltOutline {
            id: "rust-outline-test".to_owned(),
            component: component.to_path_buf(),
            digest: digest.to_owned(),
            abi: RUST_OUTLINE_ABI.to_owned(),
            record: crate::module::ModuleRecord {
                id: "rust-outline-test".to_owned(),
                path: "plugins/rust-outline".to_owned(),
                digest: format!("sha256:{digest}"),
            },
        };
        RustOutlineTool::from_prebuilt_with_fuel(
            root, &prebuilt, policy, fuel_limit,
        )
    }
}
