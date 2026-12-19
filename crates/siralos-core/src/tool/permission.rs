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
        let best = most_specific_matches(
            target,
            fold,
            self.rules.iter().map(|rule| match rule.scope {
                ReadRuleScope::File => (&rule.path, MatchScope::Exact),
                ReadRuleScope::Folder => (&rule.path, MatchScope::Subtree),
            }),
        );
        // Most specific wins: the longest matched component prefix. Equal
        // lengths cannot both cover the same target with different rules
        // unless one is a case variant of the other, and folding already
        // made that identical; the first declaration keeps its place.
        let rule =
            best.first().map_or(self.root, |index| self.rules[*index].rule);
        match rule {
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

/// Host-supplied per-path edit grant.
///
/// The root rule is always [`PermissionRule::Deny`]: a target the grant does
/// not name is not editable, and an empty grant allows nothing. The first
/// slice's rules are exact-file allows, matched by the same path-component
/// evaluator, most-specific-wins precedence, and platform case folding as
/// [`ReadPolicy`].
///
/// A grant is an exact-name authorization. Folding identifies a rule that
/// names the same file under a different spelling, but the grant does not
/// allow that spelling: a case variant is refused rather than treated as the
/// reviewed name. Refusing costs a re-grant; allowing would authorize a name
/// the Host never reviewed.
///
/// This is a separate value. [`ReadPolicy`] never consults it, and it never
/// widens a read decision. Capability policy, the protected-path classifiers,
/// and containment remain their own gates. This type performs no I/O; every
/// filesystem effect stays in the adapters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathGrant {
    rules: Vec<PathGrantRule>,
}

impl PathGrant {
    /// An empty grant: nothing is editable.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// Build a grant over exact files.
    #[must_use]
    pub fn from_files(
        files: impl IntoIterator<Item = WorkspaceRelativePath>,
    ) -> Self {
        Self {
            rules: files
                .into_iter()
                .map(|path| PathGrantRule {
                    path,
                    scope: PathGrantScope::File,
                })
                .collect(),
        }
    }

    /// The rules in declaration order.
    #[must_use]
    pub fn rules(&self) -> &[PathGrantRule] {
        &self.rules
    }

    /// Whether the grant carries no rules.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// The decision for one target.
    ///
    /// `fold` follows the platform case policy [`ReadPolicy::decide`] uses
    /// (Windows and macOS fold, Unix does not). A folded match whose spelling
    /// differs from the granted rule is still refused: the grant records the
    /// exact name.
    #[must_use]
    pub fn decide(
        &self,
        target: &WorkspaceRelativePath,
        fold: bool,
    ) -> PermissionDecision {
        let matches = most_specific_matches(
            target,
            fold,
            self.rules.iter().map(|rule| match rule.scope {
                PathGrantScope::File => (&rule.path, MatchScope::Exact),
            }),
        );
        if matches.is_empty() {
            return PermissionDecision::Deny {
                reason: "Path is not granted for editing.".to_owned(),
            };
        }
        let target_components = target.components();
        if matches.iter().any(|index| {
            self.rules[*index].path.components() == target_components
        }) {
            return PermissionDecision::Allow;
        }
        PermissionDecision::Deny {
            reason:
                "Path is a case variant of a granted edit path; the grant \
                     records the exact spelling."
                    .to_owned(),
        }
    }
}

/// What one explicit edit grant targets.
///
/// The first scoped-edit slice grants exact files only. A folder grant would
/// be a wider authority, and no code can construct one here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathGrantScope {
    /// One exact file: the rule matches only when every component matches.
    File,
}

/// One explicit path-scoped edit grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathGrantRule {
    /// The file the grant covers, relative to the workspace root.
    pub path: WorkspaceRelativePath,
    /// What the rule targets (one exact file in this slice).
    pub scope: PathGrantScope,
}

/// How far one path rule reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MatchScope {
    /// The rule's own path, component for component.
    Exact,
    /// The rule's own path and every descendant.
    Subtree,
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

/// Whether one folded rule path covers one folded target path.
///
/// Comparison is by PATH COMPONENTS, never by string prefix: a rule for
/// `notes` never covers `notes2`, and an exact rule never covers anything
/// beneath its own path.
fn covers(
    folded_rule: &[String],
    folded_target: &[String],
    scope: MatchScope,
) -> bool {
    let reaches = match scope {
        MatchScope::Exact => folded_rule.len() == folded_target.len(),
        MatchScope::Subtree => folded_rule.len() <= folded_target.len(),
    };
    reaches
        && folded_rule
            .iter()
            .zip(folded_target)
            .all(|(rule, target)| rule == target)
}

/// Every rule tied at the most specific match for `target`, in declaration
/// order.
///
/// Matching is by path components under the caller's case policy. The longest
/// matched rule wins; rules tied at that length are all returned, and a
/// single-decision caller keeps the first declaration. The grant uses the
/// whole tie set so a file granted under two spellings still matches its
/// exact one.
fn most_specific_matches<'a>(
    target: &WorkspaceRelativePath,
    fold: bool,
    rules: impl Iterator<Item = (&'a WorkspaceRelativePath, MatchScope)>,
) -> Vec<usize> {
    let target_components = folded_components(&target.components(), fold);
    let mut best: Option<usize> = None;
    let mut indexes = Vec::new();
    for (index, (rule_path, scope)) in rules.enumerate() {
        let rule_components = folded_components(&rule_path.components(), fold);
        if !covers(&rule_components, &target_components, scope) {
            continue;
        }
        match best {
            Some(length) if rule_components.len() < length => continue,
            Some(length) if rule_components.len() == length => {
                indexes.push(index);
            }
            _ => {
                best = Some(rule_components.len());
                indexes.clear();
                indexes.push(index);
            }
        }
    }
    indexes
}

#[cfg(test)]
mod tests {
    use super::{
        PathGrant, PermissionDecision, PermissionPolicy, PermissionRule,
        PolicyRule, ReadPolicy, ReadRule, ReadRuleScope, evaluate_permission,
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

    fn file_grant(paths: &[&str]) -> PathGrant {
        PathGrant::from_files(paths.iter().map(|value| path(value)))
    }

    fn refuses(reason: &str) -> PermissionDecision {
        PermissionDecision::Deny { reason: reason.to_owned() }
    }

    #[test]
    fn edit_grant_allows_only_its_exact_file() {
        let grant = file_grant(&["docs/note.txt"]);
        assert_eq!(
            grant.decide(&path("docs/note.txt"), true),
            PermissionDecision::Allow
        );
        // The grant decides on its own; folding is not what allows it.
        assert_eq!(
            grant.decide(&path("docs/note.txt"), false),
            PermissionDecision::Allow
        );
        // A sibling file, including a name that merely starts the same way.
        for sibling in ["docs/other.txt", "docs/note.txt2", "docs2/note.txt"] {
            assert_eq!(
                grant.decide(&path(sibling), true),
                refuses("Path is not granted for editing."),
                "{sibling}"
            );
        }
        // A child of the granted file path is not the granted file.
        assert_eq!(
            grant.decide(&path("docs/note.txt/child.txt"), true),
            refuses("Path is not granted for editing.")
        );
    }

    #[test]
    fn edit_grant_refuses_a_case_variant_even_under_folding() {
        let grant = file_grant(&["docs/note.txt"]);
        assert_eq!(
            grant.decide(&path("DOCS/Note.TXT"), true),
            refuses(
                "Path is a case variant of a granted edit path; the grant \
                 records the exact spelling."
            )
        );
        // Where the platform does not fold, the same spelling is simply not
        // granted at all.
        assert_eq!(
            grant.decide(&path("DOCS/Note.TXT"), false),
            refuses("Path is not granted for editing.")
        );
    }

    #[test]
    fn an_empty_edit_grant_allows_nothing() {
        let grant = PathGrant::none();
        assert!(grant.is_empty());
        assert!(grant.rules().is_empty());
        assert_eq!(grant, PathGrant::default());
        for target in ["docs/note.txt", "note.txt", "a"] {
            for fold in [true, false] {
                assert_eq!(
                    grant.decide(&path(target), fold),
                    refuses("Path is not granted for editing."),
                    "{target} fold={fold}"
                );
            }
        }
    }

    #[test]
    fn edit_grant_and_read_policy_stay_separate() {
        let grant = file_grant(&["docs/note.txt"]);
        let read = ReadPolicy::new(PermissionRule::Deny, []);
        assert_eq!(
            read.decide(&path("docs/note.txt"), true),
            refuses("Path is denied by the Host read policy.")
        );
        assert_eq!(
            grant.decide(&path("docs/note.txt"), true),
            PermissionDecision::Allow
        );
        // An allow-all read policy widens no edit, and the grant widens no
        // read: each decision is its own value.
        assert_eq!(
            ReadPolicy::allow_all().decide(&path("elsewhere.txt"), true),
            PermissionDecision::Allow
        );
        assert_eq!(
            grant.decide(&path("elsewhere.txt"), true),
            refuses("Path is not granted for editing.")
        );
    }

    #[test]
    fn edit_grant_keeps_every_tied_grant_of_the_same_file() {
        // The same file granted under two spellings: the exact spelling still
        // matches when the other declaration comes first.
        let grant = file_grant(&["docs/Note.txt", "docs/note.txt"]);
        assert_eq!(
            grant.decide(&path("docs/note.txt"), true),
            PermissionDecision::Allow
        );
        assert_eq!(
            grant.decide(&path("docs/Note.txt"), true),
            PermissionDecision::Allow
        );
    }
}
