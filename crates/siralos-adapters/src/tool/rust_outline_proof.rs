//! Developer-only Windows proof for the reference `rust_outline` tool.
//!
//! This module is test-only. It registers one Tool in a `ToolRegistry`, gives
//! it the existing `workspace.read` capability, reads through the Windows
//! handle-bound reader under the active `ReadPolicy`, and passes complete,
//! bounded source to the example-local Wasm component. The scripted provider
//! drives the existing `SiralosApplication` loop and records the follow-up
//! request.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use serde_json::{Value, json};

use siralos_core::provider::{
    CancellationSignal, ConversationItem, ModelEvent, ModelProvider,
    ModelRequest, ProviderEvent, ToolCallInput, ToolDefinition,
    ToolExecutionResult,
};
use siralos_core::tool::capability::CapabilityId;
use siralos_core::tool::permission::{
    PermissionPolicy, PermissionRule, PolicyRule, ReadPolicy, ReadRule,
    ReadRuleScope,
};
use siralos_core::tool::registry::{Tool, ToolRegistry};
use siralos_core::tool::session::SiralosApplication;
use siralos_core::workspace::bounds::{WORKSPACE_LIMITS, WorkspaceLimits};
use siralos_core::workspace::path::WorkspaceRelativePath;
use wasmtime::component::{Component, Linker};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::{
    ResourceTable, WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView,
};

use crate::workspace::handle_read::read_file_handle_bound;
use crate::workspace::read::{ReadInput, ReadMode, ReadOutcome};

wasmtime::component::bindgen!({
    path: "../../examples/rust-source-outline/wit/rust-source-outline.wit",
    world: "siralos-rust-source-outline",
});

use exports::siralos::rust_source_outline::outline::{
    DeclarationKind as WitKind, OutlineError as WitError,
    OutlineResult as WitResult,
};

const MEMORY_LIMIT_BYTES: usize = 64 * 1024 * 1024;
const FUEL_LIMIT: u64 = 100_000_000;
const READ_CONTENT_CHARS: usize = 160 * 1024;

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

struct RustOutlineTool {
    workspace: cap_std::fs::Dir,
    policy: ReadPolicy,
    limits: WorkspaceLimits,
    artifact: PathBuf,
    fuel_limit: u64,
    guest_calls: Rc<Cell<usize>>,
    capability: CapabilityId,
}

impl RustOutlineTool {
    fn new(
        root: &Path,
        policy: ReadPolicy,
        artifact: &Path,
        fuel_limit: u64,
        guest_calls: Rc<Cell<usize>>,
    ) -> Result<Self, String> {
        let workspace = cap_std::fs::Dir::open_ambient_dir(
            root,
            cap_std::ambient_authority(),
        )
        .map_err(|error| format!("open workspace: {error}"))?;
        let mut limits = WORKSPACE_LIMITS;
        limits.max_read_content_chars = READ_CONTENT_CHARS;
        Ok(Self {
            workspace,
            policy,
            limits,
            artifact: artifact.to_path_buf(),
            fuel_limit,
            guest_calls,
            capability: CapabilityId::parse("workspace.read")
                .expect("workspace.read is valid"),
        })
    }

    fn read_source(&self, path: &str) -> Result<String, ToolExecutionResult> {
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
                        message: "workspace read was truncated; rust_outline requires the complete source"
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
        self.guest_calls.set(self.guest_calls.get() + 1);
        invoke_component(&self.artifact, source, self.fuel_limit)
    }
}

impl Tool for RustOutlineTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "rust_outline".to_owned(),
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
        _cancellation: CancellationSignal<'_>,
    ) -> ToolExecutionResult {
        let Some(path) = input.get("path").and_then(Value::as_str) else {
            return ToolExecutionResult::InvalidInput {
                message: "rust_outline requires a string path.".to_owned(),
            };
        };
        match self.read_source(path) {
            Ok(source) => self.invoke(&source),
            Err(result) => result,
        }
    }
}

fn invoke_component(
    artifact: &Path,
    source: &str,
    fuel_limit: u64,
) -> ToolExecutionResult {
    let bytes = match std::fs::read(artifact) {
        Ok(bytes) => bytes,
        Err(error) => {
            return ToolExecutionResult::Failed {
                message: format!(
                    "rust_outline component artifact is unavailable: {error}"
                ),
            };
        }
    };
    let mut config = Config::new();
    config.consume_fuel(true);
    config.wasm_component_model(true);
    let engine = match Engine::new(&config) {
        Ok(engine) => engine,
        Err(error) => {
            return ToolExecutionResult::Failed {
                message: format!("rust_outline engine: {error}"),
            };
        }
    };
    let component = match Component::from_binary(&engine, &bytes) {
        Ok(component) => component,
        Err(error) => {
            return ToolExecutionResult::Failed {
                message: format!("rust_outline component: {error}"),
            };
        }
    };
    let mut linker = Linker::new(&engine);
    if let Err(error) = wasmtime_wasi::p2::add_to_linker_sync(&mut linker) {
        return ToolExecutionResult::Failed {
            message: format!("rust_outline WASI linker: {error}"),
        };
    }
    let mut store = Store::new(
        &engine,
        State {
            limits: StoreLimitsBuilder::new()
                .memory_size(MEMORY_LIMIT_BYTES)
                .build(),
            wasi: WasiCtxBuilder::new().build(),
            table: ResourceTable::new(),
        },
    );
    store.limiter(|state| &mut state.limits);
    if let Err(error) = store.set_fuel(fuel_limit) {
        return resource_or_failure(error.to_string());
    }
    let instance = match linker.instantiate(&mut store, &component) {
        Ok(instance) => instance,
        Err(error) => return resource_or_failure(error.to_string()),
    };
    let Some((_, interface)) = instance.get_export(
        &mut store,
        None,
        "siralos:rust-source-outline/outline@0.1.0",
    ) else {
        return ToolExecutionResult::Failed {
            message: "rust_outline component has no outline interface"
                .to_owned(),
        };
    };
    let Some((_, function)) =
        instance.get_export(&mut store, Some(&interface), "outline")
    else {
        return ToolExecutionResult::Failed {
            message: "rust_outline component has no outline function"
                .to_owned(),
        };
    };
    let function = match instance
        .get_typed_func::<(String,), (WitResult,)>(&mut store, function)
    {
        Ok(function) => function,
        Err(error) => {
            return ToolExecutionResult::Failed {
                message: format!("rust_outline export shape: {error}"),
            };
        }
    };
    if let Err(error) = store.set_fuel(fuel_limit) {
        return resource_or_failure(error.to_string());
    }
    let (result,) = match function.call(&mut store, (source.to_owned(),)) {
        Ok(result) => result,
        Err(error) => return resource_or_failure(error.to_string()),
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

fn resource_or_failure(message: String) -> ToolExecutionResult {
    let lower = message.to_ascii_lowercase();
    if lower.contains("fuel") || lower.contains("memory limit") {
        ToolExecutionResult::OutputLimit {
            message: format!(
                "rust_outline component resource limit: {message}"
            ),
        }
    } else {
        ToolExecutionResult::Failed {
            message: format!("rust_outline component failed: {message}"),
        }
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

struct ScriptedProvider {
    turns: Vec<Vec<ProviderEvent>>,
    next: Cell<usize>,
    requests: Rc<RefCell<Vec<ModelRequest>>>,
}

impl ScriptedProvider {
    fn outline(path: &str) -> Self {
        Self {
            turns: vec![
                vec![
                    ProviderEvent::Event(ModelEvent::ToolCall {
                        call_id: "outline-1".to_owned(),
                        tool_name: "rust_outline".to_owned(),
                        input: ToolCallInput::from_value(
                            json!({ "path": path }),
                        ),
                    }),
                    ProviderEvent::Event(ModelEvent::Completed),
                ],
                vec![
                    ProviderEvent::Event(ModelEvent::TextDelta {
                        text: "outline complete".to_owned(),
                    }),
                    ProviderEvent::Event(ModelEvent::Completed),
                ],
            ],
            next: Cell::new(0),
            requests: Rc::new(RefCell::new(Vec::new())),
        }
    }
}

impl ModelProvider for ScriptedProvider {
    type Stream<'a>
        = std::vec::IntoIter<ProviderEvent>
    where
        Self: 'a;

    fn id(&self) -> &str {
        "rust-outline-script"
    }

    fn stream<'a>(
        &'a self,
        request: &'a ModelRequest,
        _cancellation: CancellationSignal<'a>,
    ) -> Self::Stream<'a> {
        self.requests.borrow_mut().push(request.clone());
        let index = self.next.get().min(self.turns.len() - 1);
        self.next.set(index + 1);
        self.turns[index].clone().into_iter()
    }
}

fn workspace_read_policy(denied: Option<&str>) -> ReadPolicy {
    let mut rules = Vec::new();
    if let Some(path) = denied {
        rules.push(ReadRule {
            path: WorkspaceRelativePath::parse(path).expect("denied path"),
            scope: ReadRuleScope::File,
            rule: PermissionRule::Deny,
        });
    }
    ReadPolicy::new(PermissionRule::Allow, rules)
}

fn application_policy() -> PermissionPolicy {
    PermissionPolicy::from_rules([PolicyRule {
        capability: CapabilityId::parse("workspace.read")
            .expect("workspace.read"),
        rule: PermissionRule::Allow,
    }])
}

fn run_case(
    root: &Path,
    artifact: &Path,
    read_policy: ReadPolicy,
    fuel_limit: u64,
    path: &str,
) -> (ToolExecutionResult, usize, Vec<ModelRequest>) {
    let guest_calls = Rc::new(Cell::new(0));
    let tool = RustOutlineTool::new(
        root,
        read_policy,
        artifact,
        fuel_limit,
        guest_calls.clone(),
    )
    .expect("rust_outline tool");
    let registry = ToolRegistry::new(vec![Box::new(tool) as Box<dyn Tool>])
        .expect("registry");
    let provider = ScriptedProvider::outline(path);
    let requests = provider.requests.clone();
    let mut application = SiralosApplication::new(
        &provider,
        &registry,
        application_policy(),
        None,
        None,
    );
    application.send_prompt("outline it".to_owned()).expect("prompt");
    while application.poll_event().is_some() {}
    let requests = requests.borrow().clone();
    let result = requests
        .get(1)
        .and_then(|request| {
            request.messages.iter().find_map(|item| match item {
                ConversationItem::ToolResult { result, .. } => {
                    Some(result.clone())
                }
                _ => None,
            })
        })
        .expect("provider follow-up carries the tool result");
    (result, guest_calls.get(), requests)
}

fn temp_workspace() -> PathBuf {
    let unique = crate::test_support::unique();
    let root = std::env::temp_dir()
        .join(format!("siralos-rust-outline-tool-{unique}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("workspace");
    root
}

fn real_session_source() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/siralos-cli/src/interactive/session.rs")
}

#[ignore = "developer-only Windows proof: build examples/rust-source-outline for wasm32-wasip2 first"]
#[test]
fn rust_outline_tool_proof() {
    let root = temp_workspace();
    std::fs::copy(real_session_source(), root.join("session.rs"))
        .expect("session.rs copy");
    std::fs::write(root.join("private.rs"), "fn private() {}\n")
        .expect("private");
    std::fs::write(root.join("broken.rs"), "fn broken( {\n").expect("broken");
    std::fs::write(root.join("small.rs"), "fn small() {}\n").expect("small");
    std::fs::write(root.join("big.rs"), "a".repeat(200 * 1024)).expect("big");
    let artifact = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/rust-source-outline/target/wasm32-wasip2")
        .join("release/siralos_rust_source_outline.wasm");

    let allowed = workspace_read_policy(Some("private.rs"));
    let (result, calls, requests) =
        run_case(&root, &artifact, allowed.clone(), FUEL_LIMIT, "session.rs");
    assert_eq!(calls, 1);
    let ToolExecutionResult::Success { output, .. } = &result else {
        panic!("allowed source failed: {result:?}");
    };
    let text = output.to_string();
    assert!(text.contains("\"SessionComposition\""), "{text}");
    assert!(text.contains("\"SessionSkills\""), "{text}");
    assert!(text.contains("\"compose_session\""), "{text}");
    assert!(text.contains("\"kind\":\"struct\""), "{text}");
    assert!(
        requests
            .get(1)
            .is_some_and(|request| request.messages.iter().any(|item| {
                matches!(item, ConversationItem::ToolResult { tool_name, .. } if tool_name == "rust_outline")
            })),
        "provider follow-up must carry the rust_outline result"
    );
    eprintln!("allowed session.rs: {text}");

    let (denied, denied_calls, _) =
        run_case(&root, &artifact, allowed.clone(), FUEL_LIMIT, "private.rs");
    assert!(matches!(denied, ToolExecutionResult::Denied { .. }));
    assert_eq!(denied_calls, 0);
    eprintln!("denied private.rs: {denied:?}");

    let (malformed, malformed_calls, _) =
        run_case(&root, &artifact, allowed.clone(), FUEL_LIMIT, "broken.rs");
    let ToolExecutionResult::Failed { message } = &malformed else {
        panic!("malformed source returned {malformed:?}");
    };
    assert!(message.contains("invalid Rust source"), "{message}");
    assert_eq!(malformed_calls, 1);
    eprintln!("malformed broken.rs: {message}");

    let (truncated, truncated_calls, _) =
        run_case(&root, &artifact, allowed.clone(), FUEL_LIMIT, "big.rs");
    assert!(matches!(truncated, ToolExecutionResult::OutputLimit { .. }));
    assert_eq!(truncated_calls, 0);
    eprintln!("truncated big.rs: {truncated:?}");

    let (fuel, fuel_calls, _) =
        run_case(&root, &artifact, allowed, 1, "small.rs");
    assert!(matches!(fuel, ToolExecutionResult::OutputLimit { .. }));
    assert_eq!(fuel_calls, 1);
    eprintln!("fuel exhaustion small.rs: {fuel:?}");

    let _ = std::fs::remove_dir_all(&root);
}
