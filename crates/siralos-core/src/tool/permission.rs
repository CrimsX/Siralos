//! Domain-neutral Tool-loop permission evaluation.
//!
//! The archived TypeScript reference evaluated capability rules through a
//! profile-constrained policy object and added preset constraints for concrete
//! capabilities. That object graph is deleted (ADR 0045). The R7.2 slice owns
//! only the generic decision layer:
//! a Host-supplied rule per opaque [`CapabilityId`] and the exact
//! allow/ask/deny decision reasons. It ports no TypeScript
//! policy/profile object graph and creates no second authority system;
//! optional-domain capabilities remain opaque identifiers and can be
//! gated by the same rule path with zero Core changes.

use std::collections::BTreeMap;

use crate::tool::capability::CapabilityId;
use crate::workspace::path::WorkspaceRelativePath;

/// Session filesystem permission mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PermissionMode {
    /// Workspace-scoped permissions governed by the positive whitelist.
    #[default]
    Default,
    /// Host-wide access with no whitelist and control-file editing allowed.
    FullAccess,
}

impl PermissionMode {
    /// Stable wire vocabulary.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::FullAccess => "full-access",
        }
    }

    /// Parse the stable vocabulary.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "default" => Some(Self::Default),
            "full-access" => Some(Self::FullAccess),
            _ => None,
        }
    }
}

/// One positive whitelist entry over the workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhitelistEntry {
    /// Workspace-relative file or folder path.
    pub path: WorkspaceRelativePath,
    /// Whether the entry covers the path and every descendant.
    pub folder: bool,
}

/// Positive read/write whitelist for workspace files.
///
/// The default state covers the whole workspace. The first added entry
/// narrows both sets to explicit positive entries; reset restores the whole
/// workspace. Writes are always a subset of reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceWhitelist {
    unrestricted: bool,
    read: Vec<WhitelistEntry>,
    write: Vec<WhitelistEntry>,
}

impl Default for WorkspaceWhitelist {
    fn default() -> Self {
        Self::unrestricted()
    }
}

impl WorkspaceWhitelist {
    /// Start with the whole workspace readable and writable.
    #[must_use]
    pub fn unrestricted() -> Self {
        Self { unrestricted: true, read: Vec::new(), write: Vec::new() }
    }

    /// Whether both sets cover the whole workspace.
    #[must_use]
    pub fn is_unrestricted(&self) -> bool {
        self.unrestricted
    }

    /// Explicit read entries (empty while unrestricted).
    #[must_use]
    pub fn read_entries(&self) -> &[WhitelistEntry] {
        &self.read
    }

    /// Explicit write entries (empty while unrestricted).
    #[must_use]
    pub fn write_entries(&self) -> &[WhitelistEntry] {
        &self.write
    }

    fn narrow(&mut self) {
        if self.unrestricted {
            self.unrestricted = false;
            self.read.clear();
            self.write.clear();
        }
    }

    /// Add one positive read entry, narrowing the default on first use.
    pub fn allow_read(&mut self, path: WorkspaceRelativePath, folder: bool) {
        self.narrow();
        let entry = WhitelistEntry { path, folder };
        if !self.read.contains(&entry) {
            self.read.push(entry);
        }
    }

    /// Add one positive write entry and its implied read entry.
    pub fn allow_write(&mut self, path: WorkspaceRelativePath, folder: bool) {
        self.narrow();
        let entry = WhitelistEntry { path, folder };
        if !self.read.contains(&entry) {
            self.read.push(entry.clone());
        }
        if !self.write.contains(&entry) {
            self.write.push(entry);
        }
    }

    /// Restore the whole-workspace defaults.
    pub fn reset(&mut self) {
        self.unrestricted = true;
        self.read.clear();
        self.write.clear();
    }

    /// Whether the read set permits one workspace-relative path.
    #[must_use]
    pub fn allows_read(&self, path: &str, fold: bool) -> bool {
        if self.unrestricted {
            return true;
        }
        let Ok(path) = WorkspaceRelativePath::parse(path) else {
            return false;
        };
        self.read.iter().any(|entry| entry_matches(entry, &path, fold))
    }

    /// Whether the write set permits one workspace-relative path.
    #[must_use]
    pub fn allows_write(&self, path: &str, fold: bool) -> bool {
        if self.unrestricted {
            return true;
        }
        let Ok(path) = WorkspaceRelativePath::parse(path) else {
            return false;
        };
        self.write.iter().any(|entry| entry_matches(entry, &path, fold))
    }
}

fn entry_matches(
    entry: &WhitelistEntry,
    target: &WorkspaceRelativePath,
    fold: bool,
) -> bool {
    let expected: Vec<String> = entry
        .path
        .components()
        .into_iter()
        .map(|part| if fold { part.to_lowercase() } else { part.to_owned() })
        .collect();
    let actual: Vec<String> = target
        .components()
        .into_iter()
        .map(|part| if fold { part.to_lowercase() } else { part.to_owned() })
        .collect();
    if entry.folder {
        expected.len() <= actual.len()
            && expected.iter().zip(actual.iter()).all(|(a, b)| a == b)
    } else {
        expected == actual
    }
}

/// Session approval behavior for reviewable actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ApprovalMode {
    /// Every reviewable action requires a one-time host approval.
    #[default]
    Manual,
    /// Reviewable actions run without prompting unless a hook asks or denies.
    Auto,
}

impl ApprovalMode {
    /// Stable wire vocabulary.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Auto => "auto",
        }
    }

    /// Parse the stable vocabulary.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "manual" => Some(Self::Manual),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }

    /// Toggle manual and auto.
    #[must_use]
    pub const fn toggled(self) -> Self {
        match self {
            Self::Manual => Self::Auto,
            Self::Auto => Self::Manual,
        }
    }
}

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

    /// Every defined capability rule in deterministic capability order.
    pub fn entries(&self) -> Vec<(&CapabilityId, PermissionRule)> {
        self.rules
            .iter()
            .map(|(capability, rule)| (capability, *rule))
            .collect()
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

#[cfg(test)]
mod tests {
    use super::{
        PermissionDecision, PermissionMode, PermissionPolicy, PermissionRule,
        PolicyRule, WorkspaceWhitelist, evaluate_permission,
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
        WorkspaceRelativePath::parse(value).expect("path")
    }

    #[test]
    fn default_whitelist_covers_the_workspace_and_first_entry_narrows() {
        let mut whitelist = WorkspaceWhitelist::unrestricted();
        assert!(whitelist.is_unrestricted());
        assert!(whitelist.allows_read("src/main.rs", false));
        assert!(whitelist.allows_write("src/main.rs", false));

        whitelist.allow_write(path("src"), true);
        assert!(!whitelist.is_unrestricted());
        assert!(whitelist.allows_write("src/main.rs", false));
        assert!(whitelist.allows_read("src/main.rs", false));
        assert!(!whitelist.allows_write("docs/readme.md", false));
        assert!(!whitelist.allows_read("docs/readme.md", false));
        assert!(whitelist.write_entries().len() == 1);
        assert!(whitelist.read_entries().len() == 1);

        whitelist.allow_read(path("docs/readme.md"), false);
        assert!(whitelist.allows_read("docs/readme.md", false));
        assert!(!whitelist.allows_write("docs/readme.md", false));

        whitelist.reset();
        assert!(whitelist.is_unrestricted());
        assert!(whitelist.allows_read("other.txt", false));
        assert!(whitelist.allows_write("other.txt", false));
    }

    #[test]
    fn whitelist_folder_matching_and_case_folding_are_bounded() {
        let mut whitelist = WorkspaceWhitelist::unrestricted();
        whitelist.allow_read(path("src"), true);
        assert!(whitelist.allows_read("src", false));
        assert!(whitelist.allows_read("src/a/b.rs", false));
        assert!(!whitelist.allows_read("src2/a.rs", false));
        assert!(whitelist.allows_read("SRC/A.RS", true));
        assert!(!whitelist.allows_read("SRC/A.RS", false));
        assert!(!whitelist.allows_read("../outside", false));
        assert!(
            PermissionMode::parse("full-access")
                == Some(PermissionMode::FullAccess)
        );
        assert_eq!(PermissionMode::default().as_str(), "default");
    }
}
