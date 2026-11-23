//! Shared adapter for the prebuilt Rust source outline component.
//!
//! This is not a general plugin runtime. One explicitly declared, prebuilt
//! component is selected from the workspace Module manifest, its exact bytes
//! are verified against the approved package digest and outline ABI version,
//! and it is compiled once for the session. The model-facing tool reads
//! source through the existing handle-bound workspace reader under the active
//! `ReadPolicy`; the guest only ever receives source text.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use siralos_core::provider::{
    CancellationSignal, ToolDefinition, ToolExecutionResult,
};
use siralos_core::tool::capability::CapabilityId;
use siralos_core::tool::permission::ReadPolicy;
use siralos_core::tool::registry::Tool;
use siralos_core::workspace::bounds::{WORKSPACE_LIMITS, WorkspaceLimits};
use wasmtime::component::{Component, Linker};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder, Trap};
use wasmtime_wasi::{
    ResourceTable, WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView,
};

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
    OutlineResult as WitResult,
};

/// The exact outline ABI version approval is bound to.
pub const RUST_OUTLINE_ABI: &str = "siralos:rust-source-outline@0.1.0";

/// The model-facing tool name.
pub const RUST_OUTLINE_TOOL_NAME: &str = "rust_outline";

/// Memory granted to one guest call.
const MEMORY_LIMIT_BYTES: usize = 64 * 1024 * 1024;

/// Fuel granted to one normal guest call.
const FUEL_LIMIT: u64 = 100_000_000;

/// Complete-source read bound for this tool (UTF-16 units, matching the
/// workspace reader's bound).
const MAX_SOURCE_CHARS: usize = 128 * 1024;

/// One approved prebuilt outline component selected from the Module manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrebuiltOutline {
    /// The declared module id.
    pub id: String,
    /// Absolute component path inside the workspace.
    pub component: PathBuf,
    /// Approved package digest (hex, without the `sha256:` prefix).
    pub digest: String,
    /// Approved outline ABI version.
    pub abi: String,
}

/// Select one approved prebuilt outline component from `[modules.<id>]`.
///
/// The existing declaration/manifest flow is the Host approval: the
/// declaration and manifest must resolve, the manifest ABI must equal
/// [`RUST_OUTLINE_ABI`], and the component is digest-verified by
/// `resolve_module_declaration`. Unrelated declarations are ignored. A
/// matching declaration that fails verification is reported and the tool is
/// omitted by the caller.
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
        // The approval is the declaration's exact digest pin, checked again
        // against the manifest and component bytes. An omitted digest is not
        // an approval for this prebuilt plugin.
        let Some(approved_digest) = declaration.digest.as_deref() else {
            return Err(
                "rust_outline module must pin its approved digest".to_owned()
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
            digest: approved_digest
                .strip_prefix("sha256:")
                .unwrap_or(approved_digest)
                .to_owned(),
            abi: resolved.manifest.package().abi().as_str().to_owned(),
        });
    }
    match selected.len() {
        0 => Ok(None),
        1 => Ok(selected.pop()),
        _ => Err("more than one rust_outline module is declared".to_owned()),
    }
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
    /// Verify one approved prebuilt component and compile it once.
    pub fn from_prebuilt(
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
            return Err("rust_outline ABI version is not approved".to_owned());
        }
        let bytes = match read_complete_file_bounded(
            &prebuilt.component,
            MAX_COMPONENT_BYTES,
        ) {
            BoundedFileRead::Complete(bytes) => bytes,
            BoundedFileRead::TooLarge => {
                return Err(
                    "rust_outline component exceeds the byte bound".to_owned()
                );
            }
            BoundedFileRead::NotReadable | BoundedFileRead::IoError(_) => {
                return Err("rust_outline component is unavailable".to_owned());
            }
        };
        let approved = prebuilt
            .digest
            .strip_prefix("sha256:")
            .unwrap_or(&prebuilt.digest);
        if !approved
            .eq_ignore_ascii_case(&siralos_core::identity::sha256_hex(&bytes))
        {
            return Err(
                "rust_outline component digest is not approved".to_owned()
            );
        }
        let mut config = Config::new();
        config.consume_fuel(true);
        config.wasm_component_model(true);
        let engine = Engine::new(&config)
            .map_err(|_| "rust_outline engine unavailable".to_owned())?;
        let component = Component::from_binary(&engine, &bytes)
            .map_err(|_| "rust_outline component rejected".to_owned())?;
        drop(bytes);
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
        let mut linker = Linker::new(&self.engine);
        if wasmtime_wasi::p2::add_to_linker_sync(&mut linker).is_err() {
            return ToolExecutionResult::Failed {
                message: "rust_outline component unavailable".to_owned(),
            };
        }
        let mut store = Store::new(
            &self.engine,
            State {
                limits: StoreLimitsBuilder::new()
                    .memory_size(MEMORY_LIMIT_BYTES)
                    .build(),
                wasi: WasiCtxBuilder::new().build(),
                table: ResourceTable::new(),
            },
        );
        store.limiter(|state| &mut state.limits);
        if store.set_fuel(self.fuel_limit).is_err() {
            return ToolExecutionResult::OutputLimit {
                message: "rust_outline component resource limit".to_owned(),
            };
        }
        let instance = match linker.instantiate(&mut store, &self.component) {
            Ok(instance) => instance,
            Err(error) => return classify_guest_error(&error),
        };
        let Some((_, interface)) = instance.get_export(
            &mut store,
            None,
            "siralos:rust-source-outline/outline@0.1.0",
        ) else {
            return ToolExecutionResult::Failed {
                message: "rust_outline component export is unavailable"
                    .to_owned(),
            };
        };
        let Some((_, function)) =
            instance.get_export(&mut store, Some(&interface), "outline")
        else {
            return ToolExecutionResult::Failed {
                message: "rust_outline component export is unavailable"
                    .to_owned(),
            };
        };
        let function = match instance
            .get_typed_func::<(String,), (WitResult,)>(&mut store, function)
        {
            Ok(function) => function,
            Err(_) => {
                return ToolExecutionResult::Failed {
                    message: "rust_outline component export is unavailable"
                        .to_owned(),
                };
            }
        };
        if store.set_fuel(self.fuel_limit).is_err() {
            return ToolExecutionResult::OutputLimit {
                message: "rust_outline component resource limit".to_owned(),
            };
        }
        let (result,) = match function.call(&mut store, (source.to_owned(),)) {
            Ok(result) => result,
            Err(error) => return classify_guest_error(&error),
        };
        match result {
            WitResult::Success(success) => {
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
                ToolExecutionResult::Success {
                    summary: format!(
                        "outlined {} top-level declaration(s)",
                        declarations.len()
                    ),
                    output: json!({
                        "declarations": declarations,
                        "truncated": success.truncated,
                    }),
                }
            }
            WitResult::Failure(WitError::InvalidRust(message)) => {
                ToolExecutionResult::Failed {
                    message: format!("invalid Rust source: {message}"),
                }
            }
            WitResult::Failure(WitError::InputTooLarge((bytes, maximum))) => {
                ToolExecutionResult::OutputLimit {
                    message: format!(
                        "Rust source is {bytes} bytes; the outline limit is {maximum} bytes"
                    ),
                }
            }
        }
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

/// Typed Wasmtime trap classification with provider-safe wording.
fn classify_guest_error(error: &wasmtime::Error) -> ToolExecutionResult {
    if let Some(trap) = error.downcast_ref::<Trap>() {
        return match trap {
            Trap::OutOfFuel => ToolExecutionResult::OutputLimit {
                message: "rust_outline component exhausted its fuel budget"
                    .to_owned(),
            },
            Trap::MemoryOutOfBounds
            | Trap::StackOverflow
            | Trap::AllocationTooLarge => ToolExecutionResult::OutputLimit {
                message: "rust_outline component exceeded its memory budget"
                    .to_owned(),
            },
            _ => ToolExecutionResult::Failed {
                message: "rust_outline component trapped".to_owned(),
            },
        };
    }
    ToolExecutionResult::Failed {
        message: "rust_outline component failed".to_owned(),
    }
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
mod selection_tests {
    use std::fs::{create_dir_all, remove_dir_all, write};
    use std::path::{Path, PathBuf};

    use super::{RUST_OUTLINE_ABI, select_prebuilt_outline};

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
        assert!(error.contains("must pin its approved digest"), "{error}");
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
        };
        RustOutlineTool::from_prebuilt_with_fuel(
            root, &prebuilt, policy, fuel_limit,
        )
    }
}
