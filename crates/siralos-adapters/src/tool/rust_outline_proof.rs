//! Developer-only Windows proof for the shared `rust_outline` adapter.
//!
//! This module is test-only. It registers one Tool in a `ToolRegistry`, gives
//! it the existing `workspace.read` capability, drives the existing
//! `SiralosApplication` loop with a scripted provider, and exercises the
//! shared handle-bound read plus prebuilt component adapter.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use serde_json::json;

use siralos_core::provider::{
    CancellationSignal, ConversationItem, ModelEvent, ModelProvider,
    ModelRequest, ProviderEvent, ToolCallInput, ToolExecutionResult,
};
use siralos_core::tool::capability::CapabilityId;
use siralos_core::tool::permission::{
    PermissionPolicy, PermissionRule, PolicyRule, ReadPolicy, ReadRule,
    ReadRuleScope,
};
use siralos_core::tool::registry::{Tool, ToolRegistry};
use siralos_core::tool::session::SiralosApplication;
use siralos_core::workspace::path::WorkspaceRelativePath;

use crate::tool::rust_outline::outline_tool_with_fuel;

const ARTIFACT_SHA256: &str =
    "6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce";
const FUEL_LIMIT: u64 = 100_000_000;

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
    let tool = outline_tool_with_fuel(
        root,
        artifact,
        ARTIFACT_SHA256,
        read_policy,
        fuel_limit,
    )
    .expect("rust_outline tool");
    let guest_calls = tool.guest_call_counter();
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
    let calls = guest_calls.get();
    (result, calls, requests)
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
