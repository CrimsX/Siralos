//! Domain-neutral Tool-loop permission evaluation.
//!
//! The TypeScript reference evaluates `CapabilityPolicy` rules through
//! `evaluatePermission` and may add profile constraints for concrete
//! capabilities. The R7.2 slice owns only the generic decision layer:
//! a Host-supplied rule per opaque [`CapabilityId`] and the exact
//! allow/ask/deny decision reasons. It ports no TypeScript
//! policy/profile object graph and creates no second authority system;
//! optional-domain capabilities remain opaque identifiers and can be
//! gated by the same rule path with zero Core changes.

use std::collections::BTreeMap;

use crate::tool::capability::CapabilityId;
use crate::workspace::path::WorkspaceRelativePath;

/// One Host permission rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionRule {
    /// Execution is permitted without approval.
    Allow,
    /// Execution requires a reviewable preparation protocol.
    Ask,
    /// Execution is denied.
    Deny,
}

impl PermissionRule {
    /// The stable wire vocabulary.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }

    /// Parse the stable wire vocabulary.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "allow" => Some(Self::Allow),
            "ask" => Some(Self::Ask),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }
}

/// One capability-to-rule mapping for policy construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyRule {
    /// The opaque capability identifier this rule targets.
    pub capability: CapabilityId,
    /// The Host decision for that capability.
    pub rule: PermissionRule,
}

/// Immutable ordered Host permission policy.
///
/// Rules are stored in a `BTreeMap` (deterministic capability order);
/// no map iteration is observable and capability equality/order is
/// explicit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PermissionPolicy {
    rules: BTreeMap<CapabilityId, PermissionRule>,
}

impl PermissionPolicy {
    /// Build a policy from ordered rules.
    ///
    /// A later rule for the same capability replaces the earlier rule;
    /// this mirrors the single-slot record semantics of the reference
    /// policy and keeps construction total for harness fixtures.
    pub fn from_rules(rules: impl IntoIterator<Item = PolicyRule>) -> Self {
        let mut table = BTreeMap::new();
        for PolicyRule { capability, rule } in rules {
            table.insert(capability, rule);
        }
        Self { rules: table }
    }

    /// The rule for a capability, when one is defined.
    pub fn rule(&self, capability: &CapabilityId) -> Option<PermissionRule> {
        self.rules.get(capability).copied()
    }

    /// The number of rules in the policy.
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    /// Whether the policy has no rules.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Ordered iteration over the rules (capability id order).
    pub fn iter(
        &self,
    ) -> impl Iterator<Item = (&CapabilityId, PermissionRule)> {
        self.rules.iter().map(|(capability, rule)| (capability, *rule))
    }
}

/// One deterministic permission decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionDecision {
    /// The call may proceed to execution.
    Allow,
    /// Approval would be required; plain R7.2 Tools have no reviewable
    /// preparation protocol and are denied without execution by the
    /// application gate.
    Ask {
        /// The exact reference ask reason.
        reason: String,
    },
    /// The call is denied by policy.
    Deny {
        /// The exact reference denial reason.
        reason: String,
    },
}

impl PermissionDecision {
    /// The stable decision vocabulary.
    pub fn decision(&self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask { .. } => "ask",
            Self::Deny { .. } => "deny",
        }
    }

    /// The decision reason for non-allow outcomes.
    pub fn reason(&self) -> &str {
        match self {
            Self::Allow => "",
            Self::Ask { reason } | Self::Deny { reason } => reason,
        }
    }
}

/// Evaluate one capability against Host policy immediately before
/// execution.
///
/// Precedence and reasons match the reference:
/// missing rule → deny/fail-closed; explicit deny → deny; otherwise the
/// declared rule (`ask` carries the approval reason, `allow` permits).
pub fn evaluate_permission(
    capability: &CapabilityId,
    policy: &PermissionPolicy,
) -> PermissionDecision {
    let Some(rule) = policy.rule(capability) else {
        return PermissionDecision::Deny {
            reason: format!(
                "No permission rule is defined for {capability}; failing closed."
            ),
        };
    };
    match rule {
        PermissionRule::Deny => PermissionDecision::Deny {
            reason: format!("Policy denies {capability}."),
        },
        PermissionRule::Ask => PermissionDecision::Ask {
            reason: format!("Policy requires approval for {capability}."),
        },
        PermissionRule::Allow => PermissionDecision::Allow,
    }
}

/// What one explicit Read rule targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadRuleScope {
    /// One exact path: the rule matches only when every component matches.
    File,
    /// One folder subtree: the rule matches its own path and every descendant.
    Folder,
}

/// One explicit path-scoped Read rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadRule {
    /// The file or folder the rule targets, relative to the workspace root.
    pub path: WorkspaceRelativePath,
    /// Whether the rule covers one exact path or a folder subtree.
    pub scope: ReadRuleScope,
    /// The Host decision for that target and, for a folder, its descendants.
    pub rule: PermissionRule,
}

/// Host-supplied path policy for workspace reads.
///
/// One root rule plus explicit file and folder rules, matched by PATH
/// COMPONENTS. A [`ReadRuleScope::File`] rule matches its exact path only; a
/// [`ReadRuleScope::Folder`] rule matches its own path and every descendant,
/// including files created after the policy was built, because the decision is
/// derived per request from the target's components rather than from a
/// snapshot of the tree. Matching by components means a folder rule for a
/// directory covers everything beneath it and never a sibling whose name
/// merely starts the same way.
///
/// The most specific explicit rule wins, and the root rule is the fallback.
///
/// The policy can only NARROW. Capability policy
/// ([`evaluate_permission`]) and the protected-path classifiers remain their
/// own gates, and nothing here widens what either permits. This type performs
/// no I/O; every filesystem effect stays in the adapters.
///
/// Enforcement limit: the decision is taken at the effect boundary against
/// the resolved workspace-relative path, which is the same path the
/// containment resolver and the protected-path checks use. It does not bind
/// the opened object to that path — see `SECURITY.md`, "Workspace read
/// containment".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadPolicy {
    root: PermissionRule,
    rules: Vec<ReadRule>,
}

impl ReadPolicy {
    /// The CLI default: every workspace read the capability policy allows.
    #[must_use]
    pub fn allow_all() -> Self {
        Self { root: PermissionRule::Allow, rules: Vec::new() }
    }

    /// Build a policy from one root rule and its explicit path rules.
    #[must_use]
    pub fn new(
        root: PermissionRule,
        rules: impl IntoIterator<Item = ReadRule>,
    ) -> Self {
        Self { root, rules: rules.into_iter().collect() }
    }

    /// The root rule, applied when no explicit rule matches.
    #[must_use]
    pub fn root_rule(&self) -> PermissionRule {
        self.root
    }

    /// The explicit rules in declaration order.
    #[must_use]
    pub fn rules(&self) -> &[ReadRule] {
        &self.rules
    }

    /// The decision for one target.
    ///
    /// `fold` follows the platform case policy the protected-path classifiers
    /// use (Windows and macOS fold, Unix does not), so a case variant cannot
    /// address a path the policy denied.
    #[must_use]
    pub fn decide(
        &self,
        target: &WorkspaceRelativePath,
        fold: bool,
    ) -> PermissionDecision {
        let target_components = folded_components(&target.components(), fold);
        let mut best: Option<(usize, PermissionRule)> = None;
        for rule in &self.rules {
            let rule_components =
                folded_components(&rule.path.components(), fold);
            let matches = match rule.scope {
                // One exact path: same components, no more, no fewer.
                ReadRuleScope::File => {
                    rule_components.len() == target_components.len()
                }
                // The folder itself and every descendant.
                ReadRuleScope::Folder => {
                    rule_components.len() <= target_components.len()
                }
            };
            if !matches
                || !rule_components.iter().zip(target_components.iter()).all(
                    |(rule_component, target_component)| {
                        rule_component == target_component
                    },
                )
            {
                continue;
            }
            // Most specific wins: the longest matched component prefix. Equal
            // lengths cannot both cover the same target with different rules
            // unless one is a case variant of the other, and folding already
            // made that identical; the first declaration keeps its place.
            if best.is_none_or(|(length, _)| rule_components.len() > length) {
                best = Some((rule_components.len(), rule.rule));
            }
        }
        match best.map(|(_, rule)| rule).unwrap_or(self.root) {
            PermissionRule::Allow => PermissionDecision::Allow,
            PermissionRule::Deny => PermissionDecision::Deny {
                reason: "Path is denied by the Host read policy.".to_owned(),
            },
            // Read tools have no approval protocol (`PermissionDecision::Ask`
            // documents the same limit for plain tools), so a path-level ask
            // carries its reason to the caller, which refuses it.
            PermissionRule::Ask => PermissionDecision::Ask {
                reason: "Host read policy requires approval for this path."
                    .to_owned(),
            },
        }
    }
}

/// Fold path components under the platform case policy.
fn folded_components(components: &[&str], fold: bool) -> Vec<String> {
    components
        .iter()
        .map(|component| {
            if fold {
                component.to_lowercase()
            } else {
                (*component).to_owned()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{
        PermissionDecision, PermissionPolicy, PermissionRule, PolicyRule,
        ReadPolicy, ReadRule, ReadRuleScope, evaluate_permission,
    };
    use crate::tool::capability::CapabilityId;
    use crate::workspace::path::WorkspaceRelativePath;

    fn id(value: &str) -> CapabilityId {
        CapabilityId::parse(value).unwrap()
    }

    #[test]
    fn evaluates_allow_ask_deny_with_exact_reasons() {
        let capability = id("workspace.read");
        let allow = PermissionPolicy::from_rules([PolicyRule {
            capability: capability.clone(),
            rule: PermissionRule::Allow,
        }]);
        assert_eq!(
            evaluate_permission(&capability, &allow),
            PermissionDecision::Allow
        );

        let ask = PermissionPolicy::from_rules([PolicyRule {
            capability: capability.clone(),
            rule: PermissionRule::Ask,
        }]);
        assert_eq!(
            evaluate_permission(&capability, &ask),
            PermissionDecision::Ask {
                reason: "Policy requires approval for workspace.read."
                    .to_owned(),
            }
        );

        let deny = PermissionPolicy::from_rules([PolicyRule {
            capability: capability.clone(),
            rule: PermissionRule::Deny,
        }]);
        assert_eq!(
            evaluate_permission(&capability, &deny),
            PermissionDecision::Deny {
                reason: "Policy denies workspace.read.".to_owned(),
            }
        );
    }

    #[test]
    fn missing_rules_fail_closed_with_the_reference_reason() {
        assert_eq!(
            evaluate_permission(&id("future.domain"), &PermissionPolicy::default()),
            PermissionDecision::Deny {
                reason: "No permission rule is defined for future.domain; failing closed."
                    .to_owned(),
            }
        );
    }

    #[test]
    fn later_rules_replace_earlier_rules_for_one_capability() {
        let capability = id("a.b");
        let policy = PermissionPolicy::from_rules([
            PolicyRule {
                capability: capability.clone(),
                rule: PermissionRule::Allow,
            },
            PolicyRule {
                capability: capability.clone(),
                rule: PermissionRule::Deny,
            },
        ]);
        assert_eq!(
            evaluate_permission(&capability, &policy),
            PermissionDecision::Deny {
                reason: "Policy denies a.b.".to_owned(),
            }
        );
    }

    fn path(value: &str) -> WorkspaceRelativePath {
        WorkspaceRelativePath::parse(value).expect("valid path")
    }

    fn file_rule(value: &str, rule: PermissionRule) -> ReadRule {
        ReadRule { path: path(value), scope: ReadRuleScope::File, rule }
    }

    fn folder_rule(value: &str, rule: PermissionRule) -> ReadRule {
        ReadRule { path: path(value), scope: ReadRuleScope::Folder, rule }
    }

    #[test]
    fn read_policy_default_allows_and_root_deny_covers_everything() {
        assert_eq!(
            ReadPolicy::allow_all().decide(&path("src/main.rs"), true),
            PermissionDecision::Allow
        );
        let denied = ReadPolicy::new(PermissionRule::Deny, []);
        assert_eq!(
            denied.decide(&path("src/main.rs"), true),
            PermissionDecision::Deny {
                reason: "Path is denied by the Host read policy.".to_owned(),
            }
        );
    }

    #[test]
    fn a_file_rule_covers_only_its_exact_path() {
        // Deny by default, one exact file allowed.
        let policy = ReadPolicy::new(
            PermissionRule::Deny,
            [file_rule("docs/note.txt", PermissionRule::Allow)],
        );
        assert_eq!(
            policy.decide(&path("docs/note.txt"), true),
            PermissionDecision::Allow
        );
        // An exact file rule never authorizes anything beneath it.
        assert_eq!(
            policy.decide(&path("docs/note.txt/child.txt"), true),
            PermissionDecision::Deny {
                reason: "Path is denied by the Host read policy.".to_owned(),
            }
        );
    }

    #[test]
    fn read_policy_inherits_folders_and_lets_the_most_specific_rule_win() {
        // Root deny, one allowed folder, one denied file inside it.
        let policy = ReadPolicy::new(
            PermissionRule::Deny,
            [
                folder_rule("workspace", PermissionRule::Allow),
                file_rule("workspace/secret.txt", PermissionRule::Deny),
            ],
        );
        assert_eq!(
            policy.decide(&path("workspace/notes.txt"), true),
            PermissionDecision::Allow
        );
        // A file created after the policy was built inherits its folder rule:
        // the decision is derived from components, not from a tree snapshot.
        assert_eq!(
            policy.decide(&path("workspace/deep/new.txt"), true),
            PermissionDecision::Allow
        );
        assert_eq!(
            policy.decide(&path("workspace/secret.txt"), true),
            PermissionDecision::Deny {
                reason: "Path is denied by the Host read policy.".to_owned(),
            }
        );
        // A sibling with a similar name matches by component, not by prefix.
        assert_eq!(
            policy.decide(&path("workspace2/notes.txt"), true),
            PermissionDecision::Deny {
                reason: "Path is denied by the Host read policy.".to_owned(),
            }
        );
    }

    #[test]
    fn read_policy_folds_case_only_where_the_platform_does() {
        let policy = ReadPolicy::new(
            PermissionRule::Allow,
            [file_rule("docs/secret.md", PermissionRule::Deny)],
        );
        // Windows and macOS fold: a case variant cannot address the denial.
        assert!(matches!(
            policy.decide(&path("DOCS/Secret.md"), true),
            PermissionDecision::Deny { .. }
        ));
        // Unix does not fold: the same spelling is a different file.
        assert_eq!(
            policy.decide(&path("DOCS/Secret.md"), false),
            PermissionDecision::Allow
        );
    }

    #[test]
    fn read_policy_ask_carries_its_reason_for_the_caller_to_refuse() {
        let policy = ReadPolicy::new(
            PermissionRule::Allow,
            [folder_rule("notes", PermissionRule::Ask)],
        );
        assert_eq!(
            policy.decide(&path("notes/a.txt"), true),
            PermissionDecision::Ask {
                reason: "Host read policy requires approval for this path."
                    .to_owned(),
            }
        );
    }
}
