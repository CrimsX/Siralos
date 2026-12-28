//! Generic Tool Registry and the one callable Tool seam.
//!
//! The registry is a heterogeneous runtime boundary by design: the host
//! composes multiple concrete adapter Tools (workspace list/read/search
//! in `siralos-adapters`) plus deterministic stub Tools.
//! Static dispatch cannot represent a runtime selection of different
//! concrete Tool implementations in one ordered table without making
//! the registry generic over every composition, so `Box<dyn Tool>` is
//! confined to the registry entry storage. The conversation loop receives
//! `&dyn Tool` only at the single lookup/call seam.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use serde_json::Value;

use crate::provider::{
    CancellationSignal, ToolDefinition, ToolExecutionResult,
};
use crate::tool::approval::{ApprovalPreparation, ApprovalPreview};
use crate::tool::capability::CapabilityId;

/// One generic callable Tool.
///
/// A Tool exposes provider-visible metadata, its opaque capability, and
/// exactly one execution operation. It receives only detached input and
/// the read-only cancellation observation view; it cannot register
/// itself, broaden its capability, cancel the Host, or mutate Host
/// history.
pub trait Tool {
    /// The provider-visible definition (metadata only, never a runtime
    /// validator).
    fn definition(&self) -> ToolDefinition;

    /// The opaque capability required by this Tool.
    fn capability(&self) -> &CapabilityId;

    /// Whether the call is a reviewable action gated by manual approval.
    ///
    /// Plain tools return `false`. Mutation and execution tools opt in:
    /// Manual mode asks the Host resolver about the exact action; Auto
    /// mode prepares and rechecks the same action before running it.
    fn requires_approval(&self) -> bool {
        false
    }

    /// Build the reviewable preview for one proposed call.
    ///
    /// Read-only: the preview inspects state but performs no effect,
    /// so the frontend can show the exact action before authorizing
    /// it. Tools that require approval and return `None` here cannot
    /// be reviewed and are denied without execution. The default is
    /// `None` (plain tools are never approval-gated).
    fn approval_preview(&self, _input: &Value) -> Option<ApprovalPreview> {
        None
    }

    /// Prepare one immutable action for exact approval.
    ///
    /// The default is [`ApprovalPreparation::Unprepared`]: the call
    /// uses the plain preview and no prepared-action digest. A trusted Tool
    /// that needs to bind exact prepared state (for example a scoped Edit
    /// with a held file identity and before/after digests) returns
    /// [`ApprovalPreparation::Prepared`] instead. Preparation runs once
    /// before approval; the prepared binding is included in the exact action
    /// digest. [`ApprovalPreparation::Refused`] denies the call without
    /// falling back to the plain preview or executing the Tool.
    fn prepare_approval(
        &self,
        _input: &Value,
        _cancellation: CancellationSignal<'_>,
    ) -> ApprovalPreparation {
        ApprovalPreparation::Unprepared
    }

    /// Execute one call under the current Host authorization.
    ///
    /// Input validation is owned by the Tool; invalid input must return
    /// [`ToolExecutionResult::InvalidInput`] before substantive work.
    fn execute(
        &self,
        input: &Value,
        cancellation: CancellationSignal<'_>,
    ) -> ToolExecutionResult;
}

/// Registration metadata returned by [`ToolRegistry::definitions`].
#[derive(Debug, Clone, PartialEq)]
pub struct RegisteredToolInfo {
    /// Provider-visible definition.
    pub definition: ToolDefinition,
    /// The Tool's opaque capability metadata.
    pub capability: CapabilityId,
}

/// Why Tool Registry construction failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolRegistryError {
    /// Two tools declare the same exact name.
    DuplicateName(String),
}

impl ToolRegistryError {
    /// The exact externally observable rejection message.
    pub fn message(&self) -> String {
        match self {
            Self::DuplicateName(name) => {
                format!("Duplicate tool name: {name}")
            }
        }
    }
}

impl std::fmt::Display for ToolRegistryError {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ToolRegistryError {}

/// Ordered Tool Registry with atomic plugin-tail replacement.
///
/// Observable definition order is the registration order and is stored
/// independently in a `Vec`. The internal `HashMap` is used only for
/// exact case-sensitive O(1) lookup and its iteration order is never
/// observable.
pub struct ToolRegistry {
    state: RefCell<ToolRegistryState>,
}

struct ToolRegistryState {
    entries: Vec<Rc<dyn Tool>>,
    index: HashMap<String, usize>,
}

impl ToolRegistry {
    /// Build one registry from concrete tools in registration order.
    ///
    /// Duplicate names fail construction deterministically with the
    /// frozen message. Callers can later replace plugin-owned tools atomically.
    pub fn new(
        tools: impl IntoIterator<Item = Box<dyn Tool>>,
    ) -> Result<Self, ToolRegistryError> {
        let entries: Vec<Rc<dyn Tool>> =
            tools.into_iter().map(Rc::from).collect();
        Ok(Self { state: RefCell::new(build_state(entries)?) })
    }

    /// Replace tools whose names are not in retained_names.
    pub fn replace_retaining(
        &self,
        retained_names: &[String],
        replacements: impl IntoIterator<Item = Box<dyn Tool>>,
    ) -> Result<(), ToolRegistryError> {
        let retained: std::collections::BTreeSet<&str> =
            retained_names.iter().map(String::as_str).collect();
        let retained_entries: Vec<Rc<dyn Tool>> = {
            let state = self.state.borrow();
            state
                .entries
                .iter()
                .filter(|tool| {
                    retained.contains(tool.definition().name.as_str())
                })
                .cloned()
                .collect()
        };
        let mut entries = retained_entries;
        entries.extend(replacements.into_iter().map(Rc::from));
        let candidate = build_state(entries)?;
        *self.state.borrow_mut() = candidate;
        Ok(())
    }

    /// Exact case-sensitive lookup; unknown names return `None`.
    pub fn get(&self, name: &str) -> Option<Rc<dyn Tool>> {
        let state = self.state.borrow();
        let position = *state.index.get(name)?;
        state.entries.get(position).cloned()
    }

    /// Fresh registration-ordered definitions.
    ///
    /// The returned `Vec` and each `ToolDefinition` are freshly cloned
    /// owned values; caller mutation cannot affect registry state.
    pub fn definitions(&self) -> Vec<RegisteredToolInfo> {
        let state = self.state.borrow();
        state
            .entries
            .iter()
            .map(|tool| RegisteredToolInfo {
                definition: tool.definition(),
                capability: tool.capability().clone(),
            })
            .collect()
    }
}

fn build_state(
    entries: Vec<Rc<dyn Tool>>,
) -> Result<ToolRegistryState, ToolRegistryError> {
    let mut index = HashMap::new();
    for (position, tool) in entries.iter().enumerate() {
        let name = tool.definition().name;
        if index.contains_key(&name) {
            return Err(ToolRegistryError::DuplicateName(name));
        }
        index.insert(name, position);
    }
    Ok(ToolRegistryState { entries, index })
}

impl std::fmt::Debug for ToolRegistry {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        let state = self.state.borrow();
        let tools: Vec<String> =
            state.entries.iter().map(|tool| tool.definition().name).collect();
        formatter.debug_struct("ToolRegistry").field("tools", &tools).finish()
    }
}

/// Host-approved visible Tool surface produced by R7.3 projection.
///
/// When present, a proposed registered Tool whose name is absent is denied
/// before execution; when absent, the full projected registry remains the
/// request surface and no additional guard applies. R7.5 only renders this
/// detached surface and never changes it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApprovedToolSurface {
    names: std::collections::BTreeSet<String>,
}

impl ApprovedToolSurface {
    /// Build the approved surface from exact Tool names.
    pub fn new(names: impl IntoIterator<Item = String>) -> Self {
        Self { names: names.into_iter().collect() }
    }

    /// Whether a Tool name is present in the approved surface.
    pub fn contains(&self, tool_name: &str) -> bool {
        self.names.contains(tool_name)
    }
}

#[cfg(test)]
mod tests {
    use crate::provider::{
        CancellationSignal, ToolDefinition, ToolExecutionResult,
    };
    use serde_json::json;

    use super::{
        ApprovedToolSurface, CapabilityId, RegisteredToolInfo, Tool,
        ToolRegistry, ToolRegistryError,
    };

    struct StubTool {
        name: String,
        capability: CapabilityId,
    }

    impl Tool for StubTool {
        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: self.name.clone(),
                description: format!("Stub {}", self.name),
                input_schema: json!({}),
            }
        }

        fn capability(&self) -> &CapabilityId {
            &self.capability
        }

        fn execute(
            &self,
            _input: &serde_json::Value,
            _cancellation: CancellationSignal<'_>,
        ) -> ToolExecutionResult {
            ToolExecutionResult::Success {
                output: json!({ "ok": true }),
                summary: "ok".to_owned(),
            }
        }
    }

    fn tool(name: &str) -> Box<dyn Tool> {
        Box::new(StubTool {
            name: name.to_owned(),
            capability: CapabilityId::parse("workspace.read").unwrap(),
        })
    }

    #[test]
    fn rejects_duplicate_names_with_the_exact_message() {
        let error = ToolRegistry::new([tool("a.tool"), tool("a.tool")])
            .expect_err("duplicate must fail");
        assert_eq!(
            error,
            ToolRegistryError::DuplicateName("a.tool".to_owned())
        );
        assert_eq!(error.message(), "Duplicate tool name: a.tool");
    }

    #[test]
    fn lookup_is_exact_and_case_sensitive() {
        let registry =
            ToolRegistry::new([tool("a.tool"), tool("A.tool")]).unwrap();
        assert!(registry.get("a.tool").is_some());
        assert!(registry.get("A.tool").is_some());
        assert!(registry.get("a.Tool").is_none());
        assert!(registry.get("x.tool").is_none());
    }

    #[test]
    fn definitions_preserve_registration_order_and_are_detached() {
        let registry =
            ToolRegistry::new([tool("b.tool"), tool("a.tool")]).unwrap();
        let definitions = registry.definitions();
        let names: Vec<&str> = definitions
            .iter()
            .map(|info| info.definition.name.as_str())
            .collect();
        assert_eq!(names, ["b.tool", "a.tool"]);
        let mut definitions = definitions;
        definitions[0].definition.name = "mutated.tool".to_owned();
        definitions[0].capability = CapabilityId::parse("other.read").unwrap();
        assert_eq!(registry.definitions()[0].definition.name, "b.tool");
        let expected: Vec<RegisteredToolInfo> = registry.definitions();
        assert_ne!(definitions[0], expected[0]);
    }

    #[test]
    fn replace_retaining_swaps_only_unretained_tools_atomically() {
        let registry = ToolRegistry::new([
            tool("list"),
            tool("old.one"),
            tool("old.two"),
        ])
        .unwrap();
        registry
            .replace_retaining(
                &["list".to_owned()],
                [tool("new.one"), tool("new.two")],
            )
            .unwrap();
        let names: Vec<String> = registry
            .definitions()
            .into_iter()
            .map(|info| info.definition.name)
            .collect();
        assert_eq!(names, ["list", "new.one", "new.two"]);
        assert!(registry.get("old.one").is_none());
        assert!(registry.get("new.one").is_some());

        let error = registry
            .replace_retaining(
                &["list".to_owned()],
                [tool("dup"), tool("dup")],
            )
            .unwrap_err();
        assert_eq!(error, ToolRegistryError::DuplicateName("dup".to_owned()));
        let unchanged: Vec<String> = registry
            .definitions()
            .into_iter()
            .map(|info| info.definition.name)
            .collect();
        assert_eq!(unchanged, ["list", "new.one", "new.two"]);

        let error = registry
            .replace_retaining(&["list".to_owned()], [tool("list")])
            .unwrap_err();
        assert_eq!(error, ToolRegistryError::DuplicateName("list".to_owned()));
    }

    #[test]
    fn approved_surface_matches_exact_names_deterministically() {
        let surface = ApprovedToolSurface::new([
            "z.tool".to_owned(),
            "a.tool".to_owned(),
        ]);
        assert!(surface.contains("a.tool"));
        assert!(surface.contains("z.tool"));
        assert!(!surface.contains("A.tool"));
    }
}
