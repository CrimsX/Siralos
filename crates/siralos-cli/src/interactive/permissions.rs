//! Pre-run and in-session Workspace Read/Edit permission picker (Windows;
//! `--permissions`).
//!
//! The picker lists one workspace-relative directory at a time, lets the user
//! uncheck files or folders that should be denied Read for this run, and lets
//! the user grant exact-file Edit on rows whose Read is allowed. It returns the
//! session-lifetime `ReadPolicy` and exact-file `PathGrant`. It never reads file
//! contents or composes a session; cancelling starts no provider.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
};
use ratatui::Frame;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};

use siralos_adapters::workspace::list::{
    EntryKind, ListOutcome, list_directory,
};
use siralos_core::tool::permission::{
    PathGrant, PermissionDecision, PermissionRule, ReadPolicy, ReadRule,
    ReadRuleScope,
};
use siralos_core::workspace::bounds::WORKSPACE_LIMITS;
use siralos_core::workspace::path::WorkspaceRelativePath;

use super::InteractiveError;
use super::model::PermissionSelection;
use crate::sanitize::sanitize_for_display;
use crate::tui::TerminalGuard;
use crate::tui::truncate_to_width;
use crate::tui::wrap_line_to_width;

/// One selectable entry in the current directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionEntry {
    /// Full workspace-relative path (`/` separators, no trailing slash).
    pub name: String,
    /// Whether Read is allowed for this run.
    pub read: bool,
    /// Whether exact-file Edit is granted for this run.
    pub edit: bool,
    /// Whether this entry is a directory (a folder-scoped rule).
    pub is_dir: bool,
    /// A folder whose effective descendants disagree with its own checkbox.
    ///
    /// Derived from the exact policy Apply would install, never from a
    /// recursive scan: an explicit descendant rule that differs from the
    /// folder's decision makes the row `[-]`. Uniformly allowed and denied
    /// folders stay `[x]` and `[ ]`, even when their children were visited.
    pub mixed: bool,
    /// A folder whose known descendants disagree with its own Edit state.
    pub edit_mixed: bool,
}

impl PermissionEntry {
    /// The label shown in the picker; folders carry a trailing slash.
    #[must_use]
    pub fn display_name(&self) -> String {
        let base = self.name.rsplit('/').next().unwrap_or(&self.name);
        if self.is_dir { format!("{base}/") } else { base.to_owned() }
    }
}

/// One explicit user change keyed by its full workspace-relative path.
///
/// Merely visiting a row never creates an entry: navigation must not turn a
/// visited child into a policy rule. Only a Space toggle records a change.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ExplicitChoice {
    read: bool,
    /// Whether this row made an explicit Read decision. An Edit-only toggle
    /// records the current Read value without pinning a Read rule.
    read_explicit: bool,
    edit: bool,
    is_dir: bool,
}

/// The pre-run and in-session picker state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionsPicker {
    root: PathBuf,
    /// Canonical workspace-relative directory currently listed (`"."` at root).
    current_dir: String,
    entries: Vec<PermissionEntry>,
    /// Explicit toggles only, keyed by full workspace-relative path.
    explicit: BTreeMap<String, ExplicitChoice>,
    /// Policy the picker opened over; untouched paths keep these rules.
    seed_policy: ReadPolicy,
    /// Edit grant the picker opened over; untouched grants are preserved.
    seed_grant: PathGrant,
    selected: usize,
    truncated: bool,
    /// In-session reopen: warn before a changed apply and label the controls
    /// as returning to / applying within the running conversation.
    session_reopen: bool,
    /// One short navigation error, shown without leaving the picker.
    notice: Option<&'static str>,
}

impl PermissionsPicker {
    /// List the eligible regular files and directories directly in `root`.
    pub fn from_workspace(root: &Path) -> Result<Self, String> {
        Self::from_workspace_seeded(
            root,
            &ReadPolicy::allow_all(),
            &PathGrant::none(),
            false,
        )
    }

    /// List the entries and seed each checkbox from an active ReadPolicy.
    ///
    /// Used by `/permissions`: only rows the user changes are applied later.
    pub fn from_workspace_for_session(
        root: &Path,
        policy: &ReadPolicy,
    ) -> Result<Self, String> {
        Self::from_workspace_for_session_with_grant(
            root,
            policy,
            &PathGrant::none(),
        )
    }

    /// List the entries and seed each Read checkbox from an active ReadPolicy
    /// and each Edit checkbox from the active exact-file grant.
    pub fn from_workspace_for_session_with_grant(
        root: &Path,
        policy: &ReadPolicy,
        grant: &PathGrant,
    ) -> Result<Self, String> {
        Self::from_workspace_seeded(root, policy, grant, true)
    }

    fn from_workspace_seeded(
        root: &Path,
        policy: &ReadPolicy,
        grant: &PathGrant,
        session_reopen: bool,
    ) -> Result<Self, String> {
        let mut picker = Self {
            root: root.to_path_buf(),
            current_dir: ".".to_owned(),
            entries: Vec::new(),
            explicit: BTreeMap::new(),
            seed_policy: policy.clone(),
            seed_grant: grant.clone(),
            selected: 0,
            truncated: false,
            session_reopen,
            notice: None,
        };
        picker.load_directory(".")?;
        Ok(picker)
    }

    /// Load exactly one directory through the bounded lister.
    fn load_directory(&mut self, requested: &str) -> Result<(), String> {
        let outcome = list_directory(
            &self.root,
            requested,
            &WORKSPACE_LIMITS,
            &ReadPolicy::allow_all(),
        );
        let (path, listed, truncated) = match outcome {
            ListOutcome::Success { path, entries, truncated } => {
                (path, entries, truncated)
            }
            ListOutcome::Denied { message }
            | ListOutcome::Failed { message } => return Err(message),
        };
        let mut entries = Vec::new();
        for entry in listed {
            let is_dir = match entry.kind {
                EntryKind::Directory => true,
                EntryKind::File { .. } => false,
                EntryKind::Symlink | EntryKind::Other => continue,
            };
            entries.push(PermissionEntry {
                name: entry.path,
                read: false,
                edit: false,
                is_dir,
                mixed: false,
                edit_mixed: false,
            });
        }
        entries.sort_by(|left, right| left.name.cmp(&right.name));
        self.current_dir = path;
        self.entries = entries;
        self.truncated = truncated;
        self.selected = 0;
        self.notice = None;
        self.refresh_visible();
        Ok(())
    }

    /// Recompute every visible checkbox and mixed marker from the policy Apply
    /// will install.
    ///
    /// The display never reads a visited row directly: a child hidden under a
    /// newly denied folder must render unchecked, and a uniform folder denial
    /// must render `[ ]` rather than `[-]`. Called after navigation and after a
    /// toggle.
    fn refresh_visible(&mut self) {
        let policy = self.effective_policy();
        let grant = self.effective_grant(&policy);
        for entry in &mut self.entries {
            entry.read = read_is_allowed(&policy, &entry.name);
            entry.mixed = entry.is_dir
                && folder_is_mixed(&policy, &entry.name, entry.read);
            entry.edit = !entry.is_dir && edit_is_allowed(&grant, &entry.name);
            entry.edit_mixed =
                entry.is_dir && folder_edit_is_mixed(&grant, &entry.name);
        }
    }

    /// The exact edit grant this picker would install for the effective Read
    /// policy. Read-denied paths are dropped even if a seed rule named them.
    fn effective_grant(&self, policy: &ReadPolicy) -> PathGrant {
        self.compose_grant(&self.explicit, &self.seed_grant, policy)
            .unwrap_or_else(|_| self.seed_grant.clone())
    }

    /// The exact policy Apply would install for this picker.
    ///
    /// The pre-run picker always builds its one-run policy; an in-session
    /// reopen merges only explicit changes and keeps the current rules
    /// otherwise. An ambiguity falls back to the seeded policy exactly as
    /// Apply refuses it.
    fn effective_policy(&self) -> ReadPolicy {
        if self.session_reopen {
            self.policy_from_changes(&self.seed_policy)
                .ok()
                .flatten()
                .unwrap_or_else(|| self.seed_policy.clone())
        } else {
            self.policy().unwrap_or_else(|_| self.seed_policy.clone())
        }
    }

    /// Open the selected readable folder one level down.
    pub fn open_selected(&mut self) -> bool {
        let Some(entry) = self.entries.get(self.selected) else {
            return false;
        };
        // A mixed folder stays navigable even when its own checkbox is
        // unchecked: its child exception is the reason it is listed.
        if !entry.is_dir || (!entry.read && !entry.mixed) {
            return false;
        }
        let path = entry.name.clone();
        match self.load_directory(&path) {
            Ok(()) => true,
            Err(_) => {
                self.notice = Some("Cannot open that folder.");
                false
            }
        }
    }

    /// Return to the parent directory; a no-op at the workspace root.
    pub fn go_parent(&mut self) -> bool {
        if self.current_dir == "." {
            return false;
        }
        let exited = self.current_dir.clone();
        let parent = self
            .current_dir
            .rsplit_once('/')
            .map_or(".", |(parent, _)| parent)
            .to_owned();
        match self.load_directory(&parent) {
            Ok(()) => {
                if let Some(index) =
                    self.entries.iter().position(|entry| entry.name == exited)
                {
                    self.selected = index;
                }
                true
            }
            Err(_) => {
                self.notice = Some("Cannot load the parent folder.");
                false
            }
        }
    }

    /// The current workspace-relative directory (`"."` at root).
    #[must_use]
    pub fn current_directory(&self) -> &str {
        &self.current_dir
    }

    fn directory_label(&self) -> String {
        if self.current_dir == "." {
            "workspace root".to_owned()
        } else {
            format!("{}/", self.current_dir)
        }
    }

    /// The listed entries.
    #[must_use]
    pub fn entries(&self) -> &[PermissionEntry] {
        &self.entries
    }

    /// The selected row.
    #[must_use]
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Select a visible row from a pointer-driven picker.
    pub(crate) fn select(&mut self, index: usize) -> bool {
        if index >= self.entries.len() {
            return false;
        }
        self.selected = index;
        true
    }

    /// Whether the listing was truncated.
    #[must_use]
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// Move the selection up, clamped at the first row.
    pub fn move_up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    /// Move the selection down, clamped at the last row.
    pub fn move_down(&mut self) {
        if self.selected + 1 < self.entries.len() {
            self.selected += 1;
        }
    }

    /// Toggle the selected entry's Read checkbox.
    ///
    /// The desired value is the opposite of the CURRENT effective decision,
    /// not the opposite of a stale visited value. A row that is unchecked by
    /// inheritance therefore becomes an explicit allow when toggled.
    pub fn toggle(&mut self) {
        let Some(entry) = self.entries.get(self.selected) else {
            return;
        };
        let name = entry.name.clone();
        let desired_read = !entry.read;
        // Unchecking Read clears Edit on the row; accepting Edit only ever
        // happens while Read remains checked.
        let choice = ExplicitChoice {
            read: desired_read,
            read_explicit: true,
            edit: desired_read && entry.edit,
            is_dir: entry.is_dir,
        };
        self.explicit.insert(name.clone(), choice);
        self.prune_denied_edits();
        self.drop_redundant(&name);
        self.refresh_visible();
        self.notice = None;
    }

    /// Toggle the selected exact file's Edit grant.
    ///
    /// Edit implies Read: a row whose effective Read is denied is refused with
    /// a message and no state change, and folders cannot be granted (the
    /// grant names exact files only). Any other refusal leaves the picker
    /// state untouched.
    pub fn toggle_edit(&mut self) {
        let Some(entry) = self.entries.get(self.selected) else {
            return;
        };
        let name = entry.name.clone();
        if entry.is_dir {
            self.notice = Some(
                "Edit grants exact files only; open the folder and grant its files.",
            );
            return;
        }
        if !entry.read {
            self.notice = Some("Edit requires Read; allow Read first.");
            return;
        }
        let desired_edit = !entry.edit;
        let mut choice =
            self.explicit.remove(&name).unwrap_or(ExplicitChoice {
                read: entry.read,
                read_explicit: false,
                edit: false,
                is_dir: false,
            });
        choice.read = entry.read;
        choice.edit = desired_edit;
        self.explicit.insert(name.clone(), choice);
        self.drop_redundant(&name);
        self.refresh_visible();
        self.notice = None;
    }

    /// Clear Edit on every explicit row whose effective Read is now denied.
    fn prune_denied_edits(&mut self) {
        let Ok(policy) =
            self.compose_policy(&self.explicit, &self.seed_policy)
        else {
            return;
        };
        let mut cleared = Vec::new();
        for (name, choice) in &mut self.explicit {
            if choice.edit && !read_is_allowed(&policy, name) {
                choice.edit = false;
                cleared.push(name.clone());
            }
        }
        for name in cleared {
            self.drop_redundant(&name);
        }
        // A seeded Edit grant whose Read is denied must stay cleared even if
        // the ancestor Read is later re-checked in this picker. Record an
        // explicit suppression for every such untouched seed rule so the
        // restored Read policy cannot resurrect it.
        let mut suppressed = Vec::new();
        for rule in self.seed_grant.rules() {
            let name = rule.path.as_str().to_owned();
            if read_is_allowed(&policy, &name) {
                continue;
            }
            let represented = self.explicit.keys().any(|existing| {
                WorkspaceRelativePath::parse(existing)
                    .ok()
                    .is_some_and(|path| same_path(&path, &rule.path))
            });
            if !represented {
                suppressed.push(name);
            }
        }
        for name in suppressed {
            self.explicit.insert(
                name,
                ExplicitChoice {
                    read: false,
                    read_explicit: false,
                    edit: false,
                    is_dir: false,
                },
            );
        }
    }

    /// Drop an explicit row that no longer changes the effective decision.
    ///
    /// Toggling a row back to its inherited value must not keep a fresh
    /// conversation (or an unnecessary rule) alive. The comparison composes
    /// the policy WITHOUT this row, so a child exception under a changed
    /// ancestor is correctly kept.
    fn drop_redundant(&mut self, name: &str) {
        let Some(choice) = self.explicit.get(name).cloned() else {
            return;
        };
        let mut without = self.explicit.clone();
        without.remove(name);
        let Ok(policy_without) =
            self.compose_policy(&without, &self.seed_policy)
        else {
            return;
        };
        if choice.read_explicit
            && read_is_allowed(&policy_without, name) != choice.read
        {
            return;
        }
        let grant_without = self
            .compose_grant(&without, &self.seed_grant, &policy_without)
            .unwrap_or_else(|_| self.seed_grant.clone());
        if edit_is_allowed(&grant_without, name) == choice.edit {
            self.explicit.remove(name);
        }
    }

    /// Whether any explicit user change exists.
    #[must_use]
    pub fn changed(&self) -> bool {
        !self.explicit.is_empty()
    }

    /// Whether this picker is the in-session `/permissions` reopen.
    #[must_use]
    pub fn session_reopen(&self) -> bool {
        self.session_reopen
    }

    /// Merge only explicit toggles into `current`.
    ///
    /// Rules for unvisited or untouched entries are copied verbatim:
    /// navigating one directory at a time can never silently drop or invent a
    /// rule. `Ok(None)` means there is no explicit change and no replacement
    /// is needed.
    pub fn policy_from_changes(
        &self,
        current: &ReadPolicy,
    ) -> Result<Option<ReadPolicy>, String> {
        if !self.changed() {
            return Ok(None);
        }
        if let Some(ambiguity) = self.host_policy_ambiguity(current) {
            return Err(format!("{ambiguity}; the active policy was kept"));
        }
        self.compose_policy(&self.explicit, current).map(Some)
    }

    /// Merge only explicit Read and Edit toggles into the running scope.
    ///
    /// `Ok(None)` means no explicit change exists. A change confined to Edit
    /// still returns a selection even when the Read policy is unchanged.
    pub fn selection_from_changes(
        &self,
        current_policy: &ReadPolicy,
        current_grant: &PathGrant,
    ) -> Result<Option<PermissionSelection>, String> {
        if !self.changed() {
            return Ok(None);
        }
        if let Some(ambiguity) = self.host_policy_ambiguity(current_policy) {
            return Err(format!("{ambiguity}; the active policy was kept"));
        }
        let policy = self.compose_policy(&self.explicit, current_policy)?;
        let edit_grant =
            self.compose_grant(&self.explicit, current_grant, &policy)?;
        Ok(Some(PermissionSelection { policy, edit_grant }))
    }

    /// Detect explicit rows whose independent checkbox cannot state Host
    /// policy.
    ///
    /// Two cases are refused rather than guessed: an exact-file denial whose
    /// target is now a directory, and two visible names that fold to the same
    /// Host policy key. Both would make a per-row checkbox claim authority the
    /// active policy does not have.
    fn host_policy_ambiguity(
        &self,
        current: &ReadPolicy,
    ) -> Option<&'static str> {
        let mut seen: BTreeSet<Vec<String>> = BTreeSet::new();
        for (name, choice) in &self.explicit {
            let Ok(path) = WorkspaceRelativePath::parse(name) else {
                continue;
            };
            if choice.is_dir
                && current.rules().iter().any(|rule| {
                    rule.rule == PermissionRule::Deny
                        && rule.scope == ReadRuleScope::File
                        && same_path(&rule.path, &path)
                })
            {
                return Some("an exact-file denial now names a directory");
            }
            if !seen.insert(folded_path_key(&path)) {
                return Some("two visible names share one Host policy key");
            }
        }
        None
    }

    /// The number of explicit denials. One folder counts once.
    #[must_use]
    pub fn denied_count(&self) -> usize {
        self.explicit.values().filter(|choice| !choice.read).count()
    }

    /// The number of exact files currently granted Edit.
    #[must_use]
    pub fn edit_count(&self) -> usize {
        self.edit_grant().map_or(0, |grant| grant.rules().len())
    }

    /// The one-run picker message currently shown, if any.
    #[must_use]
    pub fn notice(&self) -> Option<&'static str> {
        self.notice
    }

    /// Build the one-run policy: the seeded root plus one explicit rule per
    /// toggled row.
    ///
    /// An explicit allow is kept, because it can be a necessary exception
    /// under a denied ancestor. `drop_redundant` removes toggles that add no
    /// decision, so no rule here is merely a visited row.
    pub fn policy(&self) -> Result<ReadPolicy, String> {
        self.compose_policy(&self.explicit, &self.seed_policy)
    }

    /// Build the exact-file Edit grant for this picker's effective Read
    /// policy.
    pub fn edit_grant(&self) -> Result<PathGrant, String> {
        let policy = self.policy()?;
        self.compose_grant(&self.explicit, &self.seed_grant, &policy)
    }

    /// Build the whole selection the ordinary picker Apply installs.
    pub fn selection(&self) -> Result<PermissionSelection, String> {
        let policy = self.policy()?;
        let edit_grant =
            self.compose_grant(&self.explicit, &self.seed_grant, &policy)?;
        Ok(PermissionSelection { policy, edit_grant })
    }

    /// Compose one policy from a base and the explicit rows.
    ///
    /// Every touched path loses its old exact rule first. The requested
    /// decision is then compared with inheritance from the rules that remain
    /// (including pending parent choices); an exact exception is added only
    /// when the two differ. A reassigned child therefore cannot pin a stale
    /// Allow over a later parent denial. Every untouched rule is preserved
    /// verbatim.
    fn compose_policy(
        &self,
        explicit: &BTreeMap<String, ExplicitChoice>,
        base: &ReadPolicy,
    ) -> Result<ReadPolicy, String> {
        let mut rules = base.rules().to_vec();
        let mut entries = Vec::with_capacity(explicit.len());
        for (name, choice) in explicit {
            if !choice.read_explicit {
                continue;
            }
            let path = WorkspaceRelativePath::parse(name).map_err(|_| {
                "a listed entry is not a valid workspace-relative path"
                    .to_owned()
            })?;
            entries.push((name, choice, path));
        }
        // Parents before descendants: a child's inheritance must include the
        // pending parent rules, not a later insertion.
        entries.sort_by_key(|(_, _, path)| path.components().len());
        for (_, choice, path) in entries {
            rules.retain(|rule| !same_path(&rule.path, &path));
            let inherited = path_is_allowed(
                &ReadPolicy::new(base.root_rule(), rules.clone()),
                &path,
            );
            if inherited == choice.read {
                continue;
            }
            rules.push(ReadRule {
                path,
                scope: if choice.is_dir {
                    ReadRuleScope::Folder
                } else {
                    ReadRuleScope::File
                },
                rule: if choice.read {
                    PermissionRule::Allow
                } else {
                    PermissionRule::Deny
                },
            });
        }
        Ok(ReadPolicy::new(base.root_rule(), rules))
    }

    /// Compose one exact-file Edit grant from a base and the explicit rows.
    ///
    /// Every touched path loses its old exact rule first; an explicit Edit is
    /// added only when it is effective and the effective Read policy allows
    /// that path. Untouched seed grants survive unless the Read policy now
    /// denies them, so Edit can never name a Read-denied path.
    fn compose_grant(
        &self,
        explicit: &BTreeMap<String, ExplicitChoice>,
        base: &PathGrant,
        policy: &ReadPolicy,
    ) -> Result<PathGrant, String> {
        let mut entries = Vec::with_capacity(explicit.len());
        for (name, choice) in explicit {
            let path = WorkspaceRelativePath::parse(name).map_err(|_| {
                "a listed entry is not a valid workspace-relative path"
                    .to_owned()
            })?;
            entries.push((name, choice, path));
        }
        let mut files = Vec::new();
        let mut applied: BTreeSet<Vec<String>> = BTreeSet::new();
        for rule in base.rules() {
            if entries.iter().any(|(_, _, path)| same_path(&rule.path, path)) {
                continue;
            }
            if !path_is_allowed(policy, &rule.path) {
                continue;
            }
            if applied.insert(folded_path_key(&rule.path)) {
                files.push(rule.path.clone());
            }
        }
        entries.sort_by(|left, right| left.0.cmp(right.0));
        for (_, choice, path) in entries {
            if !choice.edit || !path_is_allowed(policy, &path) {
                continue;
            }
            if applied.insert(folded_path_key(&path)) {
                files.push(path);
            }
        }
        Ok(PathGrant::from_files(files))
    }
}

/// The current directory shown as a single bounded header row, keeping the
/// leaf end of a deep path visible.
fn directory_header(label: &str, width: usize) -> String {
    const PREFIX: &str = "Directory: ";
    let label = sanitize_for_display(label);
    let budget = width.saturating_sub(PREFIX.len());
    if crate::tui::truncate_to_width(&label, budget) == label {
        return format!("{PREFIX}{label}");
    }
    let reversed: String = label.chars().rev().collect();
    let tail =
        crate::tui::truncate_to_width(&reversed, budget.saturating_sub(1));
    let mut tail: String = tail.chars().rev().collect();
    tail.insert(0, '…');
    crate::tui::truncate_to_width(&format!("{PREFIX}{tail}"), width)
}

/// The number of Deny rules in one composed Read policy.
///
/// An explicit allow exception is not a denial; counting every rule would
/// overstate what the one-run scope refuses.
#[cfg(test)]
#[must_use]
pub fn denied_rule_count(policy: &ReadPolicy) -> usize {
    policy
        .rules()
        .iter()
        .filter(|rule| rule.rule == PermissionRule::Deny)
        .count()
}

/// Whether the active policy allows Read for one parsed path.
fn path_is_allowed(policy: &ReadPolicy, path: &WorkspaceRelativePath) -> bool {
    matches!(policy.decide(path, cfg!(windows)), PermissionDecision::Allow)
}

/// Whether the active policy allows Read for one listed entry.
fn read_is_allowed(policy: &ReadPolicy, name: &str) -> bool {
    let Ok(path) = WorkspaceRelativePath::parse(name) else {
        return false;
    };
    path_is_allowed(policy, &path)
}

/// Whether the active exact-file grant allows Edit for one listed entry.
fn edit_is_allowed(grant: &PathGrant, name: &str) -> bool {
    let Ok(path) = WorkspaceRelativePath::parse(name) else {
        return false;
    };
    matches!(grant.decide(&path, cfg!(windows)), PermissionDecision::Allow)
}

/// Path components under the same platform case policy as `ReadPolicy`.
fn folded_path_key(path: &WorkspaceRelativePath) -> Vec<String> {
    let fold = cfg!(windows);
    path.components()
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

/// Path equality under the platform case policy (Windows folds).
fn same_path(
    left: &WorkspaceRelativePath,
    right: &WorkspaceRelativePath,
) -> bool {
    folded_path_key(left) == folded_path_key(right)
}

/// Whether `child` is a strict descendant of `parent` under the platform
/// case policy.
fn is_strict_descendant(
    parent: &WorkspaceRelativePath,
    child: &WorkspaceRelativePath,
) -> bool {
    let parent = folded_path_key(parent);
    let child = folded_path_key(child);
    child.len() > parent.len() && child[..parent.len()] == parent[..]
}

/// Whether one displayed folder's known descendants disagree with its
/// checkbox.
///
/// Only the explicit rules of the effective policy are inspected: the picker
/// never walks the tree and never overlays visited rows. A folder whose
/// descendants all inherit the same decision is uniform even if those rows
/// were visited.
fn folder_is_mixed(policy: &ReadPolicy, folder: &str, own_read: bool) -> bool {
    let Ok(folder_path) = WorkspaceRelativePath::parse(folder) else {
        return false;
    };
    let mut decisions: BTreeMap<Vec<String>, bool> = BTreeMap::new();
    for rule in policy.rules() {
        if is_strict_descendant(&folder_path, &rule.path) {
            decisions.insert(
                folded_path_key(&rule.path),
                read_is_allowed(policy, rule.path.as_str()),
            );
        }
    }
    decisions.values().any(|&read| read != own_read)
}

/// Whether one displayed folder has any allowed Edit grant beneath it.
///
/// A folder itself is never edit-granted (the grant names exact files only),
/// so any descendant grant makes the folder's Edit column mixed. Only the
/// grant's explicit rules are inspected; the picker never walks the tree.
fn folder_edit_is_mixed(grant: &PathGrant, folder: &str) -> bool {
    let Ok(folder_path) = WorkspaceRelativePath::parse(folder) else {
        return false;
    };
    grant.rules().iter().any(|rule| {
        is_strict_descendant(&folder_path, &rule.path)
            && edit_is_allowed(grant, rule.path.as_str())
    })
}

/// What one key did to the picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerAction {
    /// Stay in the picker.
    Continue,
    /// Apply the explicit changes and start the scoped session.
    Apply,
    /// Exit without starting a session.
    Cancel,
}

/// Handle one key. Non-press events are ignored.
pub fn handle_key(
    picker: &mut PermissionsPicker,
    key: KeyEvent,
) -> PickerAction {
    if key.kind != KeyEventKind::Press {
        return PickerAction::Continue;
    }
    match key.code {
        KeyCode::Up => {
            picker.move_up();
            PickerAction::Continue
        }
        KeyCode::Down => {
            picker.move_down();
            PickerAction::Continue
        }
        KeyCode::Right => {
            picker.open_selected();
            PickerAction::Continue
        }
        KeyCode::Left => {
            picker.go_parent();
            PickerAction::Continue
        }
        KeyCode::Char(' ') => {
            picker.toggle();
            PickerAction::Continue
        }
        KeyCode::Char('e' | 'E') => {
            picker.toggle_edit();
            PickerAction::Continue
        }
        KeyCode::Enter => PickerAction::Apply,
        KeyCode::Esc => PickerAction::Cancel,
        KeyCode::Char('c')
            if key.modifiers.contains(KeyModifiers::CONTROL) =>
        {
            PickerAction::Cancel
        }
        _ => PickerAction::Continue,
    }
}

/// The picker's rounded frame.
fn picker_block() -> Block<'static> {
    Block::default()
        .title(" Workspace Read permissions ")
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
}

/// One layout decision shared by drawing and input.
struct PickerLayout {
    inner: Rect,
    header_rows: Vec<String>,
    footer_rows: Vec<String>,
    header_area: Rect,
    file_area: Rect,
    footer_area: Rect,
    window_start: usize,
    window_end: usize,
    needs_scroll: bool,
    visible_capacity: usize,
    selected_visible: bool,
}

fn picker_layout(area: Rect, picker: &PermissionsPicker) -> PickerLayout {
    let inner = picker_block().inner(area);
    let inner_width = usize::from(inner.width);
    let mut header_rows: Vec<String> = Vec::new();
    let consequence = if picker.session_reopen() {
        "Enter applies in a fresh scoped conversation; unchanged keeps this one."
    } else {
        "Applying starts a fresh scoped conversation."
    };
    for text in [
        "Space Read, e Edit; unchecked Read denies this run.",
        "Folders cover their contents.",
        "Edit grants exact files only; commands are off.",
        consequence,
    ] {
        header_rows.extend(wrap_line_to_width(text, inner_width));
    }
    header_rows.push(directory_header(&picker.directory_label(), inner_width));
    if let Some(notice) = picker.notice {
        header_rows.extend(wrap_line_to_width(notice, inner_width));
    }
    let mut warning_rows: Vec<String> = Vec::new();
    if picker.truncated {
        let warning = if picker.session_reopen {
            "Truncated; omitted entries keep their current choice."
        } else {
            "Truncated; omitted entries stay Read-allowed."
        };
        warning_rows.extend(wrap_line_to_width(warning, inner_width));
    }
    let control_text = if picker.session_reopen {
        "↑↓ Space Read e Edit → open ← up Enter apply Esc return"
    } else {
        "↑↓ Space Read e Edit → open ← up Enter start Esc cancel"
    };
    let control_rows = wrap_line_to_width(control_text, inner_width);
    // Keep at least one physical row for the selected file (or the empty-list
    // message) before allocating optional blank separators.
    let mut free_rows = usize::from(inner.height).saturating_sub(
        header_rows.len() + warning_rows.len() + control_rows.len(),
    );
    if free_rows > 1 {
        header_rows.push(String::new());
        free_rows -= 1;
    }
    let mut footer_rows: Vec<String> = Vec::new();
    if picker.truncated && free_rows > 1 {
        footer_rows.push(String::new());
        free_rows -= 1;
    }
    footer_rows.extend(warning_rows);
    if free_rows > 1 {
        footer_rows.push(String::new());
        free_rows -= 1;
    }
    footer_rows.extend(control_rows);
    let header_height = u16::try_from(header_rows.len()).unwrap_or(u16::MAX);
    let footer_height = u16::try_from(footer_rows.len()).unwrap_or(u16::MAX);
    let file_height = u16::try_from(free_rows).unwrap_or(u16::MAX);
    let header_area = Rect {
        x: inner.x,
        y: inner.y,
        width: inner.width,
        height: header_height.min(inner.height),
    };
    let file_area = Rect {
        x: inner.x,
        y: inner.y.saturating_add(header_height),
        width: inner.width,
        height: file_height,
    };
    let footer_area = Rect {
        x: inner.x,
        y: inner.y.saturating_add(inner.height.saturating_sub(footer_height)),
        width: inner.width,
        height: footer_height.min(inner.height),
    };

    let total = picker.entries.len();
    let file_capacity = usize::from(file_area.height);
    let needs_scroll = total > file_capacity;
    let visible_capacity = if needs_scroll {
        file_capacity.saturating_sub(1).max(1)
    } else {
        file_capacity
    };
    let mut window_start = 0usize;
    if total > 0
        && picker.selected < total
        && picker.selected >= visible_capacity
    {
        window_start = picker.selected.saturating_sub(visible_capacity - 1);
        if window_start + visible_capacity > total {
            window_start = total.saturating_sub(visible_capacity);
        }
    }
    let window_end = (window_start + visible_capacity).min(total);
    let selected_visible = picker.entries.is_empty()
        || (file_capacity > 0
            && picker.selected >= window_start
            && picker.selected < window_end);

    PickerLayout {
        inner,
        header_rows,
        footer_rows,
        header_area,
        file_area,
        footer_area,
        window_start,
        window_end,
        needs_scroll,
        visible_capacity,
        selected_visible,
    }
}

fn draw_resize_hint(
    frame: &mut Frame,
    layout: &PickerLayout,
    session_reopen: bool,
) {
    let hint_text = if session_reopen {
        "Resize to show the selected entry; Esc returns."
    } else {
        "Resize to show the selected entry; Esc cancels."
    };
    let hint_rows =
        wrap_line_to_width(hint_text, usize::from(layout.inner.width));
    let hint_height = u16::try_from(hint_rows.len())
        .unwrap_or(u16::MAX)
        .min(layout.inner.height);
    let header_height = layout.inner.height.saturating_sub(hint_height);
    let header_area = Rect {
        x: layout.inner.x,
        y: layout.inner.y,
        width: layout.inner.width,
        height: header_height,
    };
    let hint_area = Rect {
        x: layout.inner.x,
        y: layout.inner.y.saturating_add(header_height),
        width: layout.inner.width,
        height: hint_height,
    };
    frame.render_widget(
        Paragraph::new(Text::from(
            layout
                .header_rows
                .iter()
                .cloned()
                .map(Line::from)
                .collect::<Vec<_>>(),
        )),
        header_area,
    );
    frame.render_widget(
        Paragraph::new(Text::from(
            hint_rows.into_iter().map(Line::from).collect::<Vec<_>>(),
        )),
        hint_area,
    );
}

/// Handle one key with the picker's current visibility decision.
///
/// When entries exist but the selected row cannot be rendered, only resize
/// (handled by the caller) and cancellation are accepted. Space, Enter, and
/// navigation leave the picker state untouched until the pane grows.
fn handle_key_with_visibility(
    picker: &mut PermissionsPicker,
    key: KeyEvent,
    selection_visible: bool,
) -> PickerAction {
    if !selection_visible && !picker.entries.is_empty() {
        if key.kind != KeyEventKind::Press {
            return PickerAction::Continue;
        }
        return match key.code {
            KeyCode::Esc => PickerAction::Cancel,
            KeyCode::Char('c')
                if key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                PickerAction::Cancel
            }
            _ => PickerAction::Continue,
        };
    }
    handle_key(picker, key)
}

/// One checkbox mark: mixed wins over the row's own decision.
fn status_mark(mixed: bool, checked: bool) -> &'static str {
    if mixed {
        "[-]"
    } else if checked {
        "[x]"
    } else {
        "[ ]"
    }
}

/// Draw the picker over the alternate screen and return whether the selected
/// entry was visible in the rendered file area.
pub fn draw_picker(frame: &mut Frame, picker: &PermissionsPicker) -> bool {
    let area = frame.area();
    frame.render_widget(Clear, area);
    frame.render_widget(picker_block(), area);
    let layout = picker_layout(area, picker);

    if !picker.entries.is_empty() && !layout.selected_visible {
        draw_resize_hint(frame, &layout, picker.session_reopen);
        return false;
    }

    frame.render_widget(
        Paragraph::new(Text::from(
            layout
                .header_rows
                .iter()
                .cloned()
                .map(Line::from)
                .collect::<Vec<_>>(),
        )),
        layout.header_area,
    );

    // One terminal row per file. The displayed label is sanitized and clipped
    // to the file area; the policy still uses the full workspace-relative
    // entry name.
    let total = picker.entries.len();
    let mut file_lines: Vec<Line<'_>> = Vec::new();
    if picker.entries.is_empty() {
        file_lines
            .push(Line::from("No eligible files or folders in this folder."));
    } else {
        for (offset, entry) in picker.entries
            [layout.window_start..layout.window_end]
            .iter()
            .enumerate()
        {
            let index = layout.window_start + offset;
            let read_mark = status_mark(entry.mixed, entry.read);
            let edit_mark = status_mark(entry.edit_mixed, entry.edit);
            let prefix = format!("{read_mark} {edit_mark} ");
            let base = entry.name.rsplit('/').next().unwrap_or(&entry.name);
            let name = sanitize_for_display(base);
            let name_width = usize::from(layout.file_area.width)
                .saturating_sub(prefix.len());
            let label = if entry.is_dir {
                // Reserve the final display cell for the folder marker so a
                // clipped folder never renders like a same-prefix file.
                let clipped =
                    truncate_to_width(&name, name_width.saturating_sub(1));
                format!("{prefix}{clipped}/")
            } else {
                format!("{prefix}{}", truncate_to_width(&name, name_width))
            };
            let line = if index == picker.selected {
                Line::from(Span::styled(
                    label,
                    Style::default().add_modifier(Modifier::REVERSED),
                ))
            } else {
                Line::from(label)
            };
            file_lines.push(line);
        }
    }
    if layout.needs_scroll {
        let remaining = total.saturating_sub(layout.visible_capacity);
        let indicator = if layout.window_start > 0 && layout.window_end < total
        {
            format!(
                "↑ {} more · ↓ {} more",
                layout.window_start,
                total - layout.window_end
            )
        } else if layout.window_end < total {
            format!("+{remaining} more ↓")
        } else {
            format!("↑ {} more", layout.window_start)
        };
        file_lines.push(
            Line::from(indicator)
                .style(Style::default().fg(ratatui::style::Color::DarkGray)),
        );
    }
    frame.render_widget(
        Paragraph::new(Text::from(file_lines)),
        layout.file_area,
    );

    let footer_lines: Vec<Line<'_>> =
        layout.footer_rows.iter().cloned().map(Line::from).collect();
    frame.render_widget(
        Paragraph::new(Text::from(footer_lines)),
        layout.footer_area,
    );
    layout.selected_visible
}

/// Run the picker over one terminal and return its final action.
///
/// This is the single drawing/input loop both the pre-run picker and the
/// in-session `/permissions` reopen use. The caller owns the terminal and the
/// input stream, so the TUI keeps its existing input owner.
fn run_picker_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    picker: &mut PermissionsPicker,
) -> Result<PickerAction, InteractiveError> {
    loop {
        let mut selection_visible = false;
        terminal
            .draw(|frame| {
                selection_visible = draw_picker(frame, picker);
            })
            .map_err(InteractiveError::Io)?;
        if !event::poll(Duration::from_millis(100))
            .map_err(InteractiveError::Io)?
        {
            continue;
        }
        let event = event::read().map_err(InteractiveError::Io)?;
        let Event::Key(key) = event else {
            continue;
        };
        match handle_key_with_visibility(picker, key, selection_visible) {
            PickerAction::Continue => {}
            PickerAction::Apply => return Ok(PickerAction::Apply),
            PickerAction::Cancel => return Ok(PickerAction::Cancel),
        }
    }
}

/// Reopen the picker inside a running scoped session.
///
/// Returns the merged policy and edit grant only when the user made an
/// explicit change; Esc or Enter with no change returns `None` and the caller
/// keeps the same conversation.
pub fn pick_session_permissions(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    root: &Path,
    current: &ReadPolicy,
    current_grant: &PathGrant,
) -> Result<Option<PermissionSelection>, InteractiveError> {
    let mut picker = PermissionsPicker::from_workspace_for_session_with_grant(
        root,
        current,
        current_grant,
    )
    .map_err(InteractiveError::Permissions)?;
    match run_picker_loop(terminal, &mut picker)? {
        PickerAction::Apply => picker
            .selection_from_changes(current, current_grant)
            .map_err(InteractiveError::Permissions),
        PickerAction::Cancel => Ok(None),
        PickerAction::Continue => {
            unreachable!("the picker loop only returns apply or cancel")
        }
    }
}

/// Open the picker from an ordinary (unscoped) session.
///
/// Explicit Apply always returns the selection, even when every entry stays
/// checked: entering the fresh scoped conversation is the user's decision.
/// Esc returns `None` and the caller keeps the current conversation.
pub fn pick_new_scope_permissions(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    root: &Path,
) -> Result<Option<PermissionSelection>, InteractiveError> {
    let mut picker = PermissionsPicker::from_workspace(root)
        .map_err(InteractiveError::Permissions)?;
    match run_picker_loop(terminal, &mut picker)? {
        PickerAction::Apply => {
            picker.selection().map(Some).map_err(InteractiveError::Permissions)
        }
        PickerAction::Cancel => Ok(None),
        PickerAction::Continue => {
            unreachable!("the picker loop only returns apply or cancel")
        }
    }
}

/// Run the interactive picker. `None` means the user cancelled.
pub fn run_permissions_picker(
    root: &Path,
) -> Result<Option<PermissionSelection>, InteractiveError> {
    let mut picker = PermissionsPicker::from_workspace(root)
        .map_err(InteractiveError::Permissions)?;
    let guard = TerminalGuard::enter().map_err(InteractiveError::Io)?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend).map_err(InteractiveError::Io)?;
    let _ = terminal.hide_cursor();
    let action = run_picker_loop(&mut terminal, &mut picker);
    let _ = terminal.show_cursor();
    drop(terminal);
    drop(guard);
    match action? {
        PickerAction::Apply => {
            picker.selection().map(Some).map_err(InteractiveError::Permissions)
        }
        PickerAction::Cancel => Ok(None),
        PickerAction::Continue => {
            unreachable!("the picker loop only returns apply or cancel")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PermissionEntry, PermissionsPicker, PickerAction, draw_picker,
        handle_key, handle_key_with_visibility, picker_layout,
    };
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;
    use std::fs;
    use std::path::PathBuf;

    use siralos_core::tool::permission::{
        PathGrant, PermissionDecision, PermissionRule, ReadPolicy, ReadRule,
        ReadRuleScope,
    };
    use siralos_core::workspace::path::WorkspaceRelativePath;

    fn fixture() -> PathBuf {
        let root = std::env::temp_dir()
            .join(super::super::unique_scratch_name("permissions-picker"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("workspace");
        fs::write(root.join("private.txt"), b"private\n").expect("private");
        fs::write(root.join("public.txt"), b"public\n").expect("public");
        root
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn frame_rows(terminal: &Terminal<TestBackend>) -> Vec<String> {
        let width = usize::from(terminal.backend().buffer().area.width).max(1);
        terminal
            .backend()
            .buffer()
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect()
    }

    fn normalized_content(rows: &[String]) -> String {
        let joined = rows
            .iter()
            .map(|row| row.replace('│', " "))
            .collect::<Vec<_>>()
            .join(" ");
        joined.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn draw_picker_test(
        terminal: &mut Terminal<TestBackend>,
        picker: &PermissionsPicker,
    ) -> bool {
        let mut visible = false;
        terminal
            .draw(|frame| {
                visible = draw_picker(frame, picker);
            })
            .expect("draw");
        visible
    }

    #[test]
    fn picker_lists_eligible_entries_and_applies_exact_file_denies() {
        let root = fixture();
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        assert_eq!(
            picker
                .entries()
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["private.txt", "public.txt"]
        );
        assert!(picker.entries().iter().all(|entry| !entry.is_dir));
        assert!(picker.entries().iter().all(|entry| entry.read));
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Char(' '))),
            PickerAction::Continue
        );
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Enter)),
            PickerAction::Apply
        );
        let policy = picker.policy().expect("policy");
        let expected_path =
            WorkspaceRelativePath::parse("public.txt").expect("path");
        let denied = policy.decide(&expected_path, false);
        assert!(matches!(
            denied,
            siralos_core::tool::permission::PermissionDecision::Allow
        ));
        let private_path =
            WorkspaceRelativePath::parse("private.txt").expect("path");
        let private = policy.decide(&private_path, false);
        assert!(matches!(
            private,
            siralos_core::tool::permission::PermissionDecision::Deny { .. }
        ));
        assert_eq!(policy.root_rule(), PermissionRule::Allow);
        assert_eq!(policy.rules().len(), 1);
        assert_eq!(policy.rules()[0].scope, ReadRuleScope::File);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn session_picker_seeds_and_merges_only_changed_rows() {
        let root = fixture();
        fs::create_dir(root.join("private-dir")).expect("private dir");
        let private =
            WorkspaceRelativePath::parse("private.txt").expect("path");
        let public = WorkspaceRelativePath::parse("public.txt").expect("path");
        let ghost = WorkspaceRelativePath::parse("ghost.txt").expect("path");
        let private_dir =
            WorkspaceRelativePath::parse("private-dir").expect("path");
        let current = ReadPolicy::new(
            PermissionRule::Allow,
            vec![
                ReadRule {
                    path: private.clone(),
                    scope: ReadRuleScope::File,
                    rule: PermissionRule::Deny,
                },
                ReadRule {
                    path: ghost.clone(),
                    scope: ReadRuleScope::File,
                    rule: PermissionRule::Deny,
                },
                ReadRule {
                    path: private_dir.clone(),
                    scope: ReadRuleScope::Folder,
                    rule: PermissionRule::Deny,
                },
            ],
        );
        let mut picker =
            PermissionsPicker::from_workspace_for_session(&root, &current)
                .expect("session picker");
        let seeded: Vec<(String, bool)> = picker
            .entries()
            .iter()
            .map(|entry| (entry.name.clone(), entry.read))
            .collect();
        assert!(seeded.contains(&("private.txt".to_owned(), false)));
        assert!(seeded.contains(&("public.txt".to_owned(), true)));
        assert!(seeded.contains(&("private-dir".to_owned(), false)));
        assert!(!picker.changed());
        assert!(
            picker
                .policy_from_changes(&current)
                .expect("unchanged merge")
                .is_none()
        );

        // Re-check the private file: only that row changes, while the omitted
        // ghost denial and the unchanged folder denial survive.
        picker.selected = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "private.txt")
            .expect("private row");
        picker.toggle();
        assert!(picker.changed());
        let merged = picker
            .policy_from_changes(&current)
            .expect("merge")
            .expect("changed policy");
        assert!(matches!(
            merged.decide(&private, true),
            PermissionDecision::Allow
        ));
        assert!(matches!(
            merged.decide(&ghost, true),
            PermissionDecision::Deny { .. }
        ));
        assert!(matches!(
            merged.decide(&private_dir, true),
            PermissionDecision::Deny { .. }
        ));

        // Unchecking the public file adds only its denial; the seed-restored
        // private denial and the omitted ghost denial remain.
        let mut picker =
            PermissionsPicker::from_workspace_for_session(&root, &current)
                .expect("session picker");
        picker.selected = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "public.txt")
            .expect("public row");
        picker.toggle();
        let merged = picker
            .policy_from_changes(&current)
            .expect("merge")
            .expect("changed policy");
        assert!(matches!(
            merged.decide(&public, true),
            PermissionDecision::Deny { .. }
        ));
        assert!(matches!(
            merged.decide(&private, true),
            PermissionDecision::Deny { .. }
        ));
        assert!(matches!(
            merged.decide(&ghost, true),
            PermissionDecision::Deny { .. }
        ));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn ambiguous_host_policy_rows_refuse_without_changing_policy() {
        let root = fixture();
        fs::create_dir(root.join("private-dir")).expect("private dir");
        let private_dir =
            WorkspaceRelativePath::parse("private-dir").expect("path");
        let current = ReadPolicy::new(
            PermissionRule::Allow,
            vec![ReadRule {
                path: private_dir.clone(),
                scope: ReadRuleScope::File,
                rule: PermissionRule::Deny,
            }],
        );
        let mut picker =
            PermissionsPicker::from_workspace_for_session(&root, &current)
                .expect("session picker");
        picker.selected = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "private-dir")
            .expect("private directory row");
        picker.toggle();
        let error = picker
            .policy_from_changes(&current)
            .expect_err("file denial on a directory must refuse");
        assert!(
            error.contains("exact-file denial now names a directory"),
            "{error}"
        );
        assert!(error.contains("active policy was kept"), "{error}");
        assert!(matches!(
            current.decide(&private_dir, true),
            PermissionDecision::Deny { .. }
        ));

        let mut explicit = std::collections::BTreeMap::new();
        for name in ["Data.txt", "data.txt"] {
            explicit.insert(
                name.to_owned(),
                super::ExplicitChoice {
                    read: true,
                    read_explicit: true,
                    edit: false,
                    is_dir: false,
                },
            );
        }
        let shared = PermissionsPicker {
            root: PathBuf::new(),
            current_dir: ".".to_owned(),
            entries: vec![
                PermissionEntry {
                    name: "Data.txt".to_owned(),
                    read: true,
                    edit: false,
                    is_dir: false,
                    mixed: false,
                    edit_mixed: false,
                },
                PermissionEntry {
                    name: "data.txt".to_owned(),
                    read: true,
                    edit: false,
                    is_dir: false,
                    mixed: false,
                    edit_mixed: false,
                },
            ],
            explicit,
            seed_policy: ReadPolicy::allow_all(),
            seed_grant: PathGrant::none(),
            selected: 0,
            truncated: false,
            session_reopen: true,
            notice: None,
        };
        let error = shared
            .policy_from_changes(&ReadPolicy::allow_all())
            .expect_err("case-folded visible names must refuse");
        assert!(
            error.contains("two visible names share one Host policy key"),
            "{error}"
        );
        assert!(error.contains("active policy was kept"), "{error}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn session_picker_explains_unchanged_and_changed_apply() {
        let root = fixture();
        let current = ReadPolicy::allow_all();
        let mut picker =
            PermissionsPicker::from_workspace_for_session(&root, &current)
                .expect("session picker");
        let mut terminal =
            Terminal::new(TestBackend::new(80, 24)).expect("terminal");
        terminal
            .draw(|frame| {
                draw_picker(frame, &picker);
            })
            .expect("draw");
        let before = normalized_content(&frame_rows(&terminal));
        assert!(
            before.contains(
                "Enter applies in a fresh scoped conversation; unchanged keeps this one."
            ),
            "an unchanged Apply keeps this conversation: {before}"
        );
        assert!(before.contains("Enter apply"));
        assert!(before.contains("Esc return"));

        picker.toggle();
        terminal
            .draw(|frame| {
                draw_picker(frame, &picker);
            })
            .expect("draw");
        let after = normalized_content(&frame_rows(&terminal));
        assert!(
            after.contains(
                "Enter applies in a fresh scoped conversation; unchanged keeps this one."
            ),
            "{after}"
        );
        picker.truncated = true;
        terminal
            .draw(|frame| {
                draw_picker(frame, &picker);
            })
            .expect("draw");
        let truncated = normalized_content(&frame_rows(&terminal));
        assert!(
            truncated.contains("omitted entries keep their current choice"),
            "{truncated}"
        );
        assert!(!truncated.contains("stay Read-allowed"), "{truncated}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn session_picker_missing_root_reports_a_listing_error() {
        let root = std::env::temp_dir().join(
            super::super::unique_scratch_name("permissions-missing-root"),
        );
        let _ = fs::remove_dir_all(&root);
        let error = PermissionsPicker::from_workspace_for_session(
            &root,
            &ReadPolicy::allow_all(),
        )
        .expect_err("a missing workspace root must surface a listing error");
        assert!(!error.is_empty());
    }

    #[test]
    fn session_picker_resize_hint_returns_instead_of_cancels() {
        let root = fixture();
        let picker = PermissionsPicker::from_workspace_for_session(
            &root,
            &ReadPolicy::allow_all(),
        )
        .expect("session picker");
        let mut terminal =
            Terminal::new(TestBackend::new(40, 6)).expect("terminal");
        terminal
            .draw(|frame| {
                draw_picker(frame, &picker);
            })
            .expect("draw");
        let content = normalized_content(&frame_rows(&terminal));
        assert!(
            content
                .contains("Resize to show the selected entry; Esc returns."),
            "{content}"
        );
        assert!(!content.contains("Esc cancels."), "{content}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn escape_cancels_without_a_policy() {
        let root = fixture();
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Esc)),
            PickerAction::Cancel
        );
        assert_eq!(picker.denied_count(), 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn picker_lists_top_level_folders_and_hides_their_children() {
        let root = fixture();
        fs::create_dir(root.join("nested")).expect("nested directory");
        fs::write(root.join("nested").join("inner.txt"), b"inner")
            .expect("nested file");
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        let names: Vec<&str> =
            picker.entries().iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["nested", "private.txt", "public.txt"],
            "one level of files and folders is selectable"
        );
        assert!(
            !names.iter().any(|name| name.contains("inner.txt")),
            "the folder's child must not be listed"
        );
        let folder = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "nested")
            .expect("folder entry");
        assert!(picker.entries()[folder].is_dir);
        assert_eq!(picker.entries()[folder].display_name(), "nested/");

        while picker.selected() != folder {
            picker.move_down();
        }
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Char(' '))),
            PickerAction::Continue
        );
        assert!(!picker.entries()[folder].read);
        assert_eq!(picker.denied_count(), 1);
        let policy = picker.policy().expect("policy");
        assert_eq!(policy.rules().len(), 1);
        assert_eq!(policy.rules()[0].scope, ReadRuleScope::Folder);
        assert_eq!(
            policy.rules()[0].path,
            WorkspaceRelativePath::parse("nested").expect("path")
        );

        // The folder rule covers a child created after the policy was built.
        fs::write(root.join("nested").join("late.txt"), b"late")
            .expect("late nested file");
        let late = WorkspaceRelativePath::parse("nested/late.txt")
            .expect("late path");
        assert!(matches!(
            policy.decide(&late, false),
            siralos_core::tool::permission::PermissionDecision::Deny { .. }
        ));

        // Rechecking restores inheritance from the root Allow.
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Char(' '))),
            PickerAction::Continue
        );
        assert!(picker.entries()[folder].read);
        assert_eq!(picker.denied_count(), 0);
        let restored = picker.policy().expect("restored policy");
        assert!(restored.rules().is_empty());
        assert_eq!(restored.root_rule(), PermissionRule::Allow);
        assert!(matches!(
            restored.decide(&late, false),
            siralos_core::tool::permission::PermissionDecision::Allow
        ));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn arrow_keys_move_and_space_toggles_the_selected_row() {
        let root = fixture();
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Down)),
            PickerAction::Continue
        );
        assert_eq!(picker.selected(), 1);
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Char(' '))),
            PickerAction::Continue
        );
        assert_eq!(picker.denied_count(), 1);
        assert!(!picker.entries()[1].read);
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Up)),
            PickerAction::Continue
        );
        assert_eq!(picker.selected(), 0);
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Char(' '))),
            PickerAction::Continue
        );
        assert_eq!(picker.denied_count(), 2);
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Enter)),
            PickerAction::Apply
        );
        assert_eq!(picker.policy().expect("policy").rules().len(), 2);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn viewport_keeps_the_last_selected_file_and_controls_visible() {
        let root = std::env::temp_dir()
            .join(super::super::unique_scratch_name("permissions-viewport"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("workspace");
        for index in 0..40 {
            let name = if (33..=37).contains(&index) {
                format!(
                    "file-{index}-weekly-product-requirements-and-implementation-notes-for-workspace-permissions.md"
                )
            } else {
                format!("file-{index:02}.txt")
            };
            fs::write(root.join(name), b"x").expect("file");
        }
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        assert_eq!(picker.entries().len(), 40);
        assert_eq!(picker.entries()[39].name, "file-39.txt");
        for _ in 0..39 {
            assert_eq!(
                handle_key(&mut picker, key(KeyCode::Down)),
                PickerAction::Continue
            );
        }
        assert_eq!(picker.selected(), 39);
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Char(' '))),
            PickerAction::Continue
        );
        assert!(!picker.entries()[39].read);

        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        draw_picker_test(&mut terminal, &picker);
        let rows = frame_rows(&terminal);
        assert!(
            rows.iter().any(|row| row.contains("[ ] [ ] file-39.txt")),
            "the selected unchecked row must stay visible: {rows:?}"
        );
        assert!(
            rows.iter().any(|row| row.contains(
                "↑↓ Space Read e Edit → open ← up Enter start Esc cancel"
            )),
            "the complete controls must stay visible: {rows:?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.contains("Folders cover their contents.")),
            "the folder explanation must be visible: {rows:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ordinary_picker_applies_even_with_every_entry_checked() {
        // The ordinary TUI's /permissions path seeds from the allow-all
        // workspace and uses `policy()` on Apply: the explicit Apply enters a
        // Scoped conversation even when nothing was toggled, unlike
        // the reopen path's `policy_from_changes` (None = keep the worker).
        let root = fixture();
        let picker = PermissionsPicker::from_workspace(&root).expect("picker");
        assert!(picker.entries().iter().all(|entry| entry.read));
        assert_eq!(picker.denied_count(), 0);
        let policy = picker.policy().expect("explicit Apply policy");
        assert!(matches!(
            policy.decide(
                &WorkspaceRelativePath::parse("private.txt").expect("path"),
                true
            ),
            PermissionDecision::Allow
        ));
        assert!(
            picker
                .policy_from_changes(&policy)
                .expect("unchanged reopen merge")
                .is_none(),
            "an unchanged reopen keeps its worker; explicit first Apply does not"
        );

        let mut terminal =
            Terminal::new(TestBackend::new(80, 24)).expect("terminal");
        draw_picker_test(&mut terminal, &picker);
        let content = normalized_content(&frame_rows(&terminal));
        assert!(
            content.contains("Applying starts a fresh scoped conversation."),
            "the consequence must be explained before Apply: {content}"
        );
        assert!(
            content
                .contains("Edit grants exact files only; commands are off."),
            "{content}"
        );
        assert!(content.contains("Enter start Esc cancel"), "{content}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cross_directory_choices_persist_and_apply_only_changes() {
        let root = fixture();
        fs::create_dir(root.join("src")).expect("src");
        fs::write(root.join("src").join("private.txt"), b"private")
            .expect("private");
        fs::write(root.join("src").join("public.txt"), b"public")
            .expect("public");
        let ghost = WorkspaceRelativePath::parse("ghost.txt").expect("path");
        let current = ReadPolicy::new(
            PermissionRule::Allow,
            vec![ReadRule {
                path: ghost.clone(),
                scope: ReadRuleScope::File,
                rule: PermissionRule::Deny,
            }],
        );
        let mut picker =
            PermissionsPicker::from_workspace_for_session(&root, &current)
                .expect("session picker");
        let src = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "src")
            .expect("src folder");
        while picker.selected() != src {
            picker.move_down();
        }
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Right)),
            PickerAction::Continue
        );
        assert_eq!(picker.current_directory(), "src");
        let names: Vec<&str> =
            picker.entries().iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, vec!["src/private.txt", "src/public.txt"]);

        let private = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "src/private.txt")
            .expect("private row");
        while picker.selected() != private {
            picker.move_down();
        }
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Char(' '))),
            PickerAction::Continue
        );
        assert!(!picker.entries()[private].read);

        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Left)),
            PickerAction::Continue
        );
        assert_eq!(picker.current_directory(), ".");
        assert_eq!(
            picker.entries()[picker.selected()].name,
            "src",
            "Left restores the exited folder as the selection"
        );
        let src = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "src")
            .expect("src folder");
        while picker.selected() != src {
            picker.move_down();
        }
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Right)),
            PickerAction::Continue
        );
        let private = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "src/private.txt")
            .expect("private row");
        assert!(
            !picker.entries()[private].read,
            "choice survives a round trip"
        );
        assert!(
            picker
                .entries()
                .iter()
                .find(|entry| entry.name == "src/public.txt")
                .expect("public row")
                .read
        );

        let merged = picker
            .policy_from_changes(&current)
            .expect("merge")
            .expect("changed policy");
        let private_path =
            WorkspaceRelativePath::parse("src/private.txt").expect("path");
        let public_path =
            WorkspaceRelativePath::parse("src/public.txt").expect("path");
        assert!(matches!(
            merged.decide(&private_path, true),
            PermissionDecision::Deny { .. }
        ));
        assert!(matches!(
            merged.decide(&public_path, true),
            PermissionDecision::Allow
        ));
        assert!(
            matches!(
                merged.decide(&ghost, true),
                PermissionDecision::Deny { .. }
            ),
            "an unvisited rule must survive"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pre_run_policy_includes_nested_denials() {
        let root = fixture();
        fs::create_dir(root.join("src")).expect("src");
        fs::write(root.join("src").join("private.txt"), b"private")
            .expect("private");
        fs::write(root.join("src").join("public.txt"), b"public")
            .expect("public");
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        let src = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "src")
            .expect("src folder");
        while picker.selected() != src {
            picker.move_down();
        }
        assert!(picker.open_selected());
        picker.toggle();
        let policy = picker.policy().expect("policy");
        let private_path =
            WorkspaceRelativePath::parse("src/private.txt").expect("path");
        let public_path =
            WorkspaceRelativePath::parse("src/public.txt").expect("path");
        assert!(matches!(
            policy.decide(&private_path, true),
            PermissionDecision::Deny { .. }
        ));
        assert!(matches!(
            policy.decide(&public_path, true),
            PermissionDecision::Allow
        ));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn toggling_a_row_back_leaves_no_explicit_change() {
        let root = fixture();
        let private =
            WorkspaceRelativePath::parse("private.txt").expect("path");
        let current = ReadPolicy::new(
            PermissionRule::Allow,
            vec![ReadRule {
                path: private.clone(),
                scope: ReadRuleScope::File,
                rule: PermissionRule::Deny,
            }],
        );
        let mut picker =
            PermissionsPicker::from_workspace_for_session(&root, &current)
                .expect("session picker");
        picker.selected = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "private.txt")
            .expect("private row");
        picker.toggle();
        assert!(picker.changed());
        let merged = picker
            .policy_from_changes(&current)
            .expect("merge")
            .expect("explicit allow");
        assert!(matches!(
            merged.decide(&private, true),
            PermissionDecision::Allow
        ));
        picker.toggle();
        assert!(
            !picker.changed(),
            "toggling back must not keep an unnecessary rule"
        );
        assert!(
            picker
                .policy_from_changes(&current)
                .expect("unchanged merge")
                .is_none(),
            "an unchanged reopen keeps the running conversation"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rechecking_a_child_before_denying_its_parent_stays_inherited() {
        let root = fixture();
        fs::create_dir(root.join("src")).expect("src");
        fs::write(root.join("src").join("private.txt"), b"private")
            .expect("private");
        fs::write(root.join("src").join("public.txt"), b"public")
            .expect("public");

        // Apply 1: deny src/private.txt from the ordinary picker.
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        open_src(&mut picker);
        assert!(picker.entries()[0].read);
        picker.toggle();
        let first = picker.policy().expect("first policy");
        assert!(matches!(
            first.decide(
                &WorkspaceRelativePath::parse("src/private.txt")
                    .expect("path"),
                true
            ),
            PermissionDecision::Deny { .. }
        ));

        // Apply 2: recheck it while src/ still allows Read. Removing the old
        // exact deny is enough; inheritance from the remaining rules already
        // allows it, so no exact Allow exception may survive.
        let mut second_picker =
            PermissionsPicker::from_workspace_for_session(&root, &first)
                .expect("second picker");
        open_src(&mut second_picker);
        second_picker.toggle();
        let second = second_picker
            .policy_from_changes(&first)
            .expect("second merge")
            .expect("changed policy");
        assert!(
            second.rules().is_empty(),
            "inherited Allow must not become an exact rule: {:?}",
            second.rules()
        );

        // Apply 3: deny src/. The inherited child allowance must vanish.
        let mut third_picker =
            PermissionsPicker::from_workspace_for_session(&root, &second)
                .expect("third picker");
        let src = third_picker
            .entries()
            .iter()
            .position(|entry| entry.name == "src")
            .expect("src folder");
        third_picker.selected = src;
        third_picker.toggle();
        assert!(!third_picker.entries()[src].read);
        assert!(!third_picker.entries()[src].mixed);
        let third = third_picker
            .policy_from_changes(&second)
            .expect("third merge")
            .expect("changed policy");
        for name in ["src", "src/private.txt", "src/public.txt"] {
            let path = WorkspaceRelativePath::parse(name).expect("path");
            assert!(
                matches!(
                    third.decide(&path, true),
                    PermissionDecision::Deny { .. }
                ),
                "{name} must inherit the parent denial"
            );
        }
        assert_eq!(super::denied_rule_count(&third), 1);
        let _ = fs::remove_dir_all(&root);
    }

    /// Select and open `src/` from a picker at the workspace root.
    fn open_src(picker: &mut PermissionsPicker) {
        let src = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "src")
            .expect("src folder");
        picker.selected = src;
        assert!(picker.open_selected());
    }

    #[test]
    fn pending_child_allow_and_parent_deny_compose_parent_first() {
        let root = fixture();
        fs::create_dir(root.join("src")).expect("src");
        fs::write(root.join("src").join("private.txt"), b"private")
            .expect("private");
        fs::write(root.join("src").join("public.txt"), b"public")
            .expect("public");
        let seed = ReadPolicy::new(
            PermissionRule::Allow,
            vec![ReadRule {
                path: WorkspaceRelativePath::parse("src/private.txt")
                    .expect("path"),
                scope: ReadRuleScope::File,
                rule: PermissionRule::Deny,
            }],
        );
        let mut picker =
            PermissionsPicker::from_workspace_for_session(&root, &seed)
                .expect("session picker");
        open_src(&mut picker);
        assert!(!picker.entries()[0].read);
        picker.toggle();
        assert!(picker.entries()[0].read);
        assert!(picker.go_parent());
        // The parent denial is a pending explicit row while the child Allow
        // is still pending: composition must apply the parent first.
        picker.toggle();
        let src = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "src")
            .expect("src folder");
        assert!(!picker.entries()[src].read);
        assert!(picker.entries()[src].mixed);
        let mut terminal =
            Terminal::new(TestBackend::new(80, 24)).expect("terminal");
        draw_picker_test(&mut terminal, &picker);
        let rows = frame_rows(&terminal);
        assert!(
            rows.iter().any(|row| row.contains("[-] [ ] src/")),
            "the pending child Allow keeps the parent mixed: {rows:?}"
        );
        let merged = picker
            .policy_from_changes(&seed)
            .expect("merge")
            .expect("changed policy");
        let private =
            WorkspaceRelativePath::parse("src/private.txt").expect("path");
        let public =
            WorkspaceRelativePath::parse("src/public.txt").expect("path");
        assert!(matches!(
            merged.decide(&private, true),
            PermissionDecision::Allow
        ));
        assert!(matches!(
            merged.decide(&public, true),
            PermissionDecision::Deny { .. }
        ));
        assert!(matches!(
            merged.decide(
                &WorkspaceRelativePath::parse("src").expect("src"),
                true
            ),
            PermissionDecision::Deny { .. }
        ));
        assert_eq!(super::denied_rule_count(&merged), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_genuine_child_allow_under_a_denied_parent_survives_composition() {
        let root = fixture();
        fs::create_dir(root.join("src")).expect("src");
        fs::write(root.join("src").join("private.txt"), b"private")
            .expect("private");
        fs::write(root.join("src").join("public.txt"), b"public")
            .expect("public");
        let denied_parent = ReadPolicy::new(
            PermissionRule::Allow,
            vec![ReadRule {
                path: WorkspaceRelativePath::parse("src").expect("path"),
                scope: ReadRuleScope::Folder,
                rule: PermissionRule::Deny,
            }],
        );
        let mut picker = PermissionsPicker::from_workspace_for_session(
            &root,
            &denied_parent,
        )
        .expect("session picker");
        // The uniform denial is not navigable through the UI; list it
        // directly so the toggle models an explicit exception the user can
        // reach once the folder becomes mixed.
        picker.load_directory("src").expect("child listing");
        picker.selected = 0;
        assert!(!picker.entries()[0].read);
        picker.toggle();
        let merged = picker
            .policy_from_changes(&denied_parent)
            .expect("merge")
            .expect("changed policy");
        let private =
            WorkspaceRelativePath::parse("src/private.txt").expect("path");
        assert!(
            matches!(merged.decide(&private, true), PermissionDecision::Allow),
            "src/private.txt must keep the explicit Allow"
        );
        assert!(matches!(
            merged.decide(
                &WorkspaceRelativePath::parse("src/public.txt").expect("path"),
                true
            ),
            PermissionDecision::Deny { .. }
        ));
        assert_eq!(super::denied_rule_count(&merged), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn visiting_children_does_not_make_a_denied_parent_mixed() {
        let root = fixture();
        fs::create_dir(root.join("src")).expect("src");
        fs::write(root.join("src").join("private.txt"), b"private")
            .expect("private");
        fs::write(root.join("src").join("public.txt"), b"public")
            .expect("public");
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        let src = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "src")
            .expect("src folder");
        while picker.selected() != src {
            picker.move_down();
        }
        assert!(picker.open_selected());
        assert!(
            picker.entries().iter().all(|entry| entry.read),
            "both children start allowed"
        );
        assert!(picker.go_parent());

        // The rows were only VISITED. Denying the parent applies uniformly;
        // the visited children must not survive as checked rows or as a
        // mixed-folder override.
        picker.toggle();
        let src = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "src")
            .expect("src folder");
        assert!(!picker.entries()[src].read);
        assert!(
            !picker.entries()[src].mixed,
            "a uniform folder denial is not mixed"
        );
        let mut terminal =
            Terminal::new(TestBackend::new(80, 24)).expect("terminal");
        draw_picker_test(&mut terminal, &picker);
        let rows = frame_rows(&terminal);
        assert!(
            rows.iter().any(|row| row.contains("[ ] [ ] src/")),
            "the denied parent must render [ ]: {rows:?}"
        );
        assert!(
            !rows.iter().any(|row| row.contains("[-] [ ] src/")),
            "{rows:?}"
        );

        let policy = picker.policy().expect("policy");
        for name in ["src/private.txt", "src/public.txt"] {
            let path = WorkspaceRelativePath::parse(name).expect("path");
            assert!(
                matches!(
                    policy.decide(&path, true),
                    PermissionDecision::Deny { .. }
                ),
                "{name} must follow the parent denial"
            );
        }
        // The child checkboxes now derive from that same policy: a direct
        // listing of the denied folder shows both rows unchecked.
        picker.load_directory("src").expect("denied child listing");
        assert!(picker.entries().iter().all(|entry| !entry.read));
        let reopened =
            PermissionsPicker::from_workspace_for_session(&root, &policy)
                .expect("reopened picker");
        let src = reopened
            .entries()
            .iter()
            .position(|entry| entry.name == "src")
            .expect("src folder");
        assert!(!reopened.entries()[src].read);
        assert!(!reopened.entries()[src].mixed);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_folder_with_a_denied_child_renders_mixed_and_stays_navigable() {
        let root = fixture();
        fs::create_dir(root.join("src")).expect("src");
        fs::write(root.join("src").join("private.txt"), b"private")
            .expect("private");
        fs::write(root.join("src").join("public.txt"), b"public")
            .expect("public");
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        let src = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "src")
            .expect("src folder");
        assert!(
            !picker.entries()[src].mixed,
            "an untouched folder is uniform"
        );
        while picker.selected() != src {
            picker.move_down();
        }
        assert!(picker.open_selected());
        // private.txt sorts first and stays the only denied child.
        assert_eq!(picker.entries()[0].name, "src/private.txt");
        picker.toggle();
        assert!(picker.go_parent(), "mixed folders stay navigable");

        let src = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "src")
            .expect("src folder");
        assert!(picker.entries()[src].read, "the folder itself is allowed");
        assert!(
            picker.entries()[src].mixed,
            "one denied child makes the allowed folder mixed"
        );
        let mut terminal =
            Terminal::new(TestBackend::new(80, 24)).expect("terminal");
        draw_picker_test(&mut terminal, &picker);
        let rows = frame_rows(&terminal);
        assert!(
            rows.iter().any(|row| row.contains("[-] [ ] src/")),
            "the mixed folder must render [-]: {rows:?}"
        );

        // Re-enabling the child returns the parent to [x].
        while picker.selected()
            != picker
                .entries()
                .iter()
                .position(|entry| entry.name == "src")
                .expect("src folder")
        {
            picker.move_down();
        }
        assert!(picker.open_selected());
        picker.toggle();
        assert!(picker.entries()[0].read);
        assert!(picker.go_parent());
        let src = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "src")
            .expect("src folder");
        assert!(!picker.entries()[src].mixed);
        assert!(picker.entries()[src].read);

        // Deny again, Apply, and reopen from the applied policy: the mixed
        // state is derived from the exact-file rule without expanding again.
        while picker.selected() != src {
            picker.move_down();
        }
        assert!(picker.open_selected());
        picker.toggle();
        assert!(picker.go_parent());
        let policy = picker.policy().expect("policy");
        assert_eq!(super::denied_rule_count(&policy), 1);
        let denied =
            WorkspaceRelativePath::parse("src/private.txt").expect("path");
        assert!(matches!(
            policy.decide(&denied, true),
            PermissionDecision::Deny { .. }
        ));
        let reopened =
            PermissionsPicker::from_workspace_for_session(&root, &policy)
                .expect("reopened picker");
        let src = reopened
            .entries()
            .iter()
            .position(|entry| entry.name == "src")
            .expect("src folder");
        assert!(reopened.entries()[src].mixed);
        assert!(reopened.entries()[src].read);

        // A denied folder with an explicit allowed child is mixed too, and it
        // must stay navigable so the exception remains reachable.
        let denied_folder = ReadPolicy::new(
            PermissionRule::Allow,
            vec![
                ReadRule {
                    path: WorkspaceRelativePath::parse("src").expect("path"),
                    scope: ReadRuleScope::Folder,
                    rule: PermissionRule::Deny,
                },
                ReadRule {
                    path: WorkspaceRelativePath::parse("src/private.txt")
                        .expect("path"),
                    scope: ReadRuleScope::File,
                    rule: PermissionRule::Allow,
                },
            ],
        );
        let mut denied_picker = PermissionsPicker::from_workspace_for_session(
            &root,
            &denied_folder,
        )
        .expect("denied picker");
        let src = denied_picker
            .entries()
            .iter()
            .position(|entry| entry.name == "src")
            .expect("src folder");
        assert!(!denied_picker.entries()[src].read);
        assert!(denied_picker.entries()[src].mixed);
        while denied_picker.selected() != src {
            denied_picker.move_down();
        }
        assert!(
            denied_picker.open_selected(),
            "a mixed folder stays navigable even when its folder rule denies it"
        );
        assert_eq!(denied_picker.current_directory(), "src");
        assert!(denied_picker.entries()[0].read, "the explicit child allow");
        assert!(!denied_picker.entries()[1].read, "the inherited denial");
        // Adding another explicit choice must preserve the seeded child allow.
        denied_picker.selected = 1;
        denied_picker.toggle();
        let merged = denied_picker
            .policy_from_changes(&denied_folder)
            .expect("merge")
            .expect("changed policy");
        for name in ["src/private.txt", "src/public.txt"] {
            let path = WorkspaceRelativePath::parse(name).expect("path");
            assert!(matches!(
                merged.decide(&path, true),
                PermissionDecision::Allow
            ));
        }
        assert!(matches!(
            merged.decide(
                &WorkspaceRelativePath::parse("src").expect("src"),
                true
            ),
            PermissionDecision::Deny { .. }
        ));
        assert_eq!(
            super::denied_rule_count(&merged),
            1,
            "the folder denial counts once; the two allow exceptions do not"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unreadable_folder_does_not_open_and_left_at_root_is_a_noop() {
        let root = fixture();
        fs::create_dir(root.join("src")).expect("src");
        fs::write(root.join("src").join("inner.txt"), b"inner")
            .expect("inner");
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        assert!(!picker.go_parent());
        assert_eq!(picker.current_directory(), ".");
        let src = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "src")
            .expect("src folder");
        while picker.selected() != src {
            picker.move_down();
        }
        picker.toggle();
        assert!(!picker.open_selected());
        assert_eq!(picker.current_directory(), ".");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pending_parent_allow_seeds_nested_entries_as_allowed() {
        let root = fixture();
        fs::create_dir(root.join("src")).expect("src");
        fs::write(root.join("src").join("private.txt"), b"private")
            .expect("private");
        fs::write(root.join("src").join("public.txt"), b"public")
            .expect("public");
        let src_path = WorkspaceRelativePath::parse("src").expect("path");
        let current = ReadPolicy::new(
            PermissionRule::Allow,
            vec![ReadRule {
                path: src_path,
                scope: ReadRuleScope::Folder,
                rule: PermissionRule::Deny,
            }],
        );
        let mut picker =
            PermissionsPicker::from_workspace_for_session(&root, &current)
                .expect("session picker");
        let src = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "src")
            .expect("src folder");
        while picker.selected() != src {
            picker.move_down();
        }
        assert!(!picker.entries()[src].read);
        picker.toggle();
        assert!(picker.open_selected());
        assert!(
            picker.entries().iter().all(|entry| entry.read),
            "a pending parent allow must seed newly visited children as readable"
        );
        let merged = picker
            .policy_from_changes(&current)
            .expect("merge")
            .expect("changed policy");
        assert!(matches!(
            merged.decide(
                &WorkspaceRelativePath::parse("src/private.txt")
                    .expect("path"),
                true
            ),
            PermissionDecision::Allow
        ));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn nested_session_picker_keeps_navigation_state_at_60x11() {
        let root = fixture();
        fs::create_dir(root.join("src")).expect("src");
        fs::write(root.join("src").join("private.txt"), b"private")
            .expect("private");
        fs::write(root.join("src").join("public.txt"), b"public")
            .expect("public");
        let mut picker = PermissionsPicker::from_workspace_for_session(
            &root,
            &ReadPolicy::allow_all(),
        )
        .expect("session picker");
        let src = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "src")
            .expect("src folder");
        while picker.selected() != src {
            picker.move_down();
        }
        assert!(picker.open_selected());
        assert_eq!(picker.current_directory(), "src");
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Char(' '))),
            PickerAction::Continue
        );

        let backend = TestBackend::new(60, 11);
        let mut terminal = Terminal::new(backend).expect("terminal");
        draw_picker_test(&mut terminal, &picker);
        let rows = frame_rows(&terminal);
        let content = normalized_content(&rows);
        assert!(
            content.contains("Directory: src/"),
            "the current directory must be visible: {content:?}"
        );
        assert!(
            rows.iter().any(|row| row.contains("[ ] [ ] private.txt")),
            "the selected nested checkbox must stay visible: {rows:?}"
        );
        assert!(
            content.contains(
                "Enter applies in a fresh scoped conversation; unchanged keeps this one."
            ),
            "the explanation must stay visible: {content:?}"
        );
        assert!(
            content.contains(
                "↑↓ Space Read e Edit → open ← up Enter apply Esc return"
            ),
            "the controls must stay visible: {content:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn directory_header_sanitizes_before_clipping() {
        let header = super::directory_header("src/\u{1b}[31mprivate", 60);
        assert!(!header.contains('\u{1b}'), "{header:?}");
        assert!(header.contains("private"), "{header:?}");
    }

    #[test]
    fn deep_directory_header_stays_one_row_and_keeps_the_leaf() {
        let root = fixture();
        let mut path = root.clone();
        for index in 1..=7 {
            path = path.join(format!("level-{index:02}"));
            fs::create_dir(&path).expect("level");
        }
        fs::write(path.join("leaf.txt"), b"leaf").expect("leaf");
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        for _ in 1..=7 {
            let next = picker
                .entries()
                .iter()
                .position(|entry| entry.is_dir)
                .expect("next directory");
            while picker.selected() != next {
                picker.move_down();
            }
            assert!(picker.open_selected());
        }
        let backend = TestBackend::new(60, 11);
        let mut terminal = Terminal::new(backend).expect("terminal");
        draw_picker_test(&mut terminal, &picker);
        let rows = frame_rows(&terminal);
        let content = normalized_content(&rows);
        assert!(
            content.contains("Directory: …") && content.contains("level-07/"),
            "the deep path must keep its leaf on one row: {content:?}"
        );
        assert!(
            rows.iter().any(|row| row.contains("[x] [ ] leaf.txt")),
            "the selected leaf must stay visible: {rows:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn folder_open_failure_shows_a_local_notice() {
        let root = fixture();
        fs::create_dir(root.join("src")).expect("src");
        fs::write(root.join("src").join("inner.txt"), b"inner")
            .expect("inner");
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        let src = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "src")
            .expect("src folder");
        while picker.selected() != src {
            picker.move_down();
        }
        fs::remove_dir_all(root.join("src")).expect("remove src");
        assert!(!picker.open_selected());
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        draw_picker_test(&mut terminal, &picker);
        let content = normalized_content(&frame_rows(&terminal));
        assert!(
            content.contains("Cannot open that folder."),
            "a local failure notice must be visible: {content:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn narrow_picker_wraps_copy_and_keeps_the_footer_readable() {
        let root = std::env::temp_dir()
            .join(super::super::unique_scratch_name("permissions-narrow"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("workspace");
        fs::write(root.join("only.txt"), b"x").expect("file");
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        picker.truncated = true;
        assert_eq!(picker.entries().len(), 1);

        let backend = TestBackend::new(46, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        draw_picker_test(&mut terminal, &picker);
        let rows = frame_rows(&terminal);
        let content = normalized_content(&rows);
        assert!(
            rows.iter().any(|row| row.contains("[x] [ ] only.txt")),
            "the file row must be visible: {rows:?}"
        );
        assert!(
            content.contains("Folders cover their contents."),
            "the full folder explanation must be visible: {content:?}"
        );
        assert!(
            content.contains(
                "↑↓ Space Read e Edit → open ← up Enter start Esc cancel"
            ),
            "all four controls must be visible: {content:?}"
        );
        assert!(
            content.contains("Truncated; omitted entries stay Read-allowed."),
            "the full truncation warning must be visible: {content:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reserved_file_row_stays_visible_at_narrow_heights() {
        for (width, height, truncated) in
            [(46u16, 13u16, false), (46u16, 16u16, true), (80u16, 9u16, false)]
        {
            let root = std::env::temp_dir().join(
                super::super::unique_scratch_name(&format!(
                    "permissions-reserved-{width}-{height}-{truncated}"
                )),
            );
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).expect("workspace");
            fs::write(root.join("only.txt"), b"x").expect("file");
            let mut picker =
                PermissionsPicker::from_workspace(&root).expect("picker");
            picker.truncated = truncated;
            assert_eq!(picker.entries().len(), 1);

            let backend = TestBackend::new(width, height);
            let mut terminal = Terminal::new(backend).expect("terminal");
            draw_picker_test(&mut terminal, &picker);
            let rows = frame_rows(&terminal);
            let content = normalized_content(&rows);
            assert!(
                rows.iter().any(|row| row.contains("[x] [ ] only.txt")),
                "case {width}x{height} truncated={truncated}: the checked \
                 file row must be visible before Space: {rows:?}"
            );
            assert!(
                content.contains("Folders cover their contents."),
                "case {width}x{height} truncated={truncated}: the full deny \
                 explanation must be visible: {content:?}"
            );
            assert!(
                content.contains(
                    "↑↓ Space Read e Edit → open ← up Enter start Esc cancel"
                ),
                "case {width}x{height} truncated={truncated}: the complete \
                 controls must be visible: {content:?}"
            );
            if truncated {
                assert!(
                    content.contains(
                        "Truncated; omitted entries stay Read-allowed."
                    ),
                    "case {width}x{height}: the full Read-allowed warning \
                     must be visible: {content:?}"
                );
            }

            assert_eq!(
                handle_key(&mut picker, key(KeyCode::Char(' '))),
                PickerAction::Continue
            );
            assert!(!picker.entries()[0].read);
            draw_picker_test(&mut terminal, &picker);
            let rows = frame_rows(&terminal);
            let content = normalized_content(&rows);
            assert!(
                rows.iter().any(|row| row.contains("[ ] [ ] only.txt")),
                "case {width}x{height} truncated={truncated}: the unchecked \
                 file row must be visible immediately after Space: {rows:?}"
            );
            assert!(
                content.contains(
                    "↑↓ Space Read e Edit → open ← up Enter start Esc cancel"
                ),
                "case {width}x{height} truncated={truncated}: the controls \
                 must remain visible after Space: {content:?}"
            );
            if truncated {
                assert!(
                    content.contains(
                        "Truncated; omitted entries stay Read-allowed."
                    ),
                    "case {width}x{height}: the Read-allowed warning must \
                     remain visible after Space: {content:?}"
                );
            }
            let _ = fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn long_file_and_folder_labels_remain_distinct_at_46_columns() {
        for (case, tail) in [("heart", "❤️"), ("katakana", "ｶﾞ")] {
            let root =
                std::env::temp_dir().join(super::super::unique_scratch_name(
                    &format!("permissions-long-labels-{case}"),
                ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).expect("workspace");
            let shared = format!("{}{tail}", "p".repeat(38));
            let file = format!("{shared}-file.txt");
            let folder = format!("{shared}-folder");
            fs::write(root.join(&file), b"x").expect("file");
            fs::create_dir(root.join(&folder)).expect("folder");
            let mut picker =
                PermissionsPicker::from_workspace(&root).expect("picker");
            assert_eq!(picker.entries().len(), 2);

            let backend = TestBackend::new(46, 24);
            let mut terminal = Terminal::new(backend).expect("terminal");
            draw_picker_test(&mut terminal, &picker);
            let rows = frame_rows(&terminal);
            let entry_rows: Vec<&String> =
                rows.iter().filter(|row| row.contains("[x] ")).collect();
            assert_eq!(
                entry_rows.len(),
                2,
                "both rows must be visible: {rows:?}"
            );
            assert_ne!(
                entry_rows[0], entry_rows[1],
                "a long file and folder sharing a prefix must render differently"
            );
            for row in &entry_rows {
                assert!(
                    row.trim_start_matches('│').starts_with("[x] "),
                    "the checkbox must stay intact: {row:?}"
                );
            }
            let folder_rows = entry_rows
                .iter()
                .filter(|row| row.trim_matches('│').trim_end().ends_with('/'))
                .count();
            assert_eq!(
                folder_rows, 1,
                "only the folder row must end in '/': {entry_rows:?}"
            );

            // Toggle the known folder and confirm its unchecked row keeps the
            // slash while the checked file row does not gain one.
            let folder_index = picker
                .entries()
                .iter()
                .position(|entry| entry.name == folder)
                .expect("folder entry");
            while picker.selected() < folder_index {
                picker.move_down();
            }
            picker.toggle();
            draw_picker_test(&mut terminal, &picker);
            let rows = frame_rows(&terminal);
            let unchecked_folder = rows
                .iter()
                .find(|row| {
                    row.trim_start_matches('│').starts_with("[ ] [ ]")
                        && row.ends_with('│')
                })
                .expect("unchecked folder row");
            assert!(
                unchecked_folder.trim_matches('│').trim_end().ends_with('/'),
                "the unchecked folder row must end in '/': {unchecked_folder:?}"
            );
            let checked_file = rows
                .iter()
                .find(|row| {
                    row.trim_start_matches('│').starts_with("[x] [ ]")
                        && row.ends_with('│')
                })
                .expect("checked file row");
            assert!(
                !checked_file.trim_matches('│').trim_end().ends_with('/'),
                "the checked file row must not end in '/': {checked_file:?}"
            );

            // The rule targets the original relative path, not the clipped label.
            let policy = picker.policy().expect("policy");
            assert_eq!(policy.rules().len(), 1);
            assert_eq!(policy.rules()[0].scope, ReadRuleScope::Folder);
            assert_eq!(
                policy.rules()[0].path,
                WorkspaceRelativePath::parse(&folder).expect("folder path")
            );
            let _ = fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn session_picker_keeps_checkbox_warning_and_controls_at_60x11() {
        let root = std::env::temp_dir().join(
            super::super::unique_scratch_name("permissions-session-60x11"),
        );
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("workspace");
        fs::write(root.join("only.txt"), b"x").expect("file");
        let mut picker = PermissionsPicker::from_workspace_for_session(
            &root,
            &ReadPolicy::allow_all(),
        )
        .expect("session picker");
        let area = Rect::new(0, 0, 60, 11);
        let layout = picker_layout(area, &picker);
        assert!(layout.selected_visible);
        assert_eq!(
            handle_key_with_visibility(
                &mut picker,
                key(KeyCode::Char(' ')),
                layout.selected_visible,
            ),
            PickerAction::Continue
        );
        assert!(!picker.entries()[0].read);

        let backend = TestBackend::new(60, 11);
        let mut terminal = Terminal::new(backend).expect("terminal");
        draw_picker_test(&mut terminal, &picker);
        let rows = frame_rows(&terminal);
        let content = normalized_content(&rows);
        assert!(
            rows.iter().any(|row| row.contains("[ ] [ ] only.txt")),
            "the changed checkbox must stay visible: {rows:?}"
        );
        assert!(
            content.contains(
                "Enter applies in a fresh scoped conversation; unchanged keeps this one."
            ),
            "the explanation must stay visible: {content:?}"
        );
        assert!(
            content.contains(
                "↑↓ Space Read e Edit → open ← up Enter apply Esc return"
            ),
            "the apply/return controls must stay visible: {content:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn sixty_by_eleven_truncated_shows_the_selected_entry() {
        let root = std::env::temp_dir()
            .join(super::super::unique_scratch_name("permissions-60x11"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("workspace");
        fs::write(root.join("only.txt"), b"x").expect("file");
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        picker.truncated = true;
        let area = Rect::new(0, 0, 60, 11);
        let layout = picker_layout(area, &picker);
        assert!(layout.selected_visible);

        let backend = TestBackend::new(60, 11);
        let mut terminal = Terminal::new(backend).expect("terminal");
        draw_picker_test(&mut terminal, &picker);
        let rows = frame_rows(&terminal);
        let content = normalized_content(&rows);
        assert!(
            rows.iter().any(|row| row.contains("[x] [ ] only.txt")),
            "the selected entry must be visible at 60x11: {rows:?}"
        );
        assert!(
            content.contains("Truncated; omitted entries stay Read-allowed."),
            "the shortened warning must be visible: {content:?}"
        );
        assert!(
            content.contains(
                "↑↓ Space Read e Edit → open ← up Enter start Esc cancel"
            ),
            "the controls must be visible: {content:?}"
        );

        assert_eq!(
            handle_key_with_visibility(
                &mut picker,
                key(KeyCode::Char(' ')),
                layout.selected_visible,
            ),
            PickerAction::Continue
        );
        assert!(!picker.entries()[0].read);
        draw_picker_test(&mut terminal, &picker);
        let rows = frame_rows(&terminal);
        assert!(
            rows.iter().any(|row| row.contains("[ ] [ ] only.txt")),
            "Space must visibly uncheck the entry at 60x11: {rows:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn hidden_selection_requires_resize_and_keeps_space_enter_inert() {
        let root = std::env::temp_dir()
            .join(super::super::unique_scratch_name("permissions-hidden"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("workspace");
        fs::write(root.join("only.txt"), b"x").expect("file");
        fs::write(root.join("second.txt"), b"y").expect("second file");
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        picker.truncated = true;
        assert_eq!(picker.entries().len(), 2);

        let backend = TestBackend::new(60, 8);
        let mut terminal = Terminal::new(backend).expect("terminal");
        let visible = draw_picker_test(&mut terminal, &picker);
        assert!(!visible, "60x8 cannot show the selected entry");
        let rows = frame_rows(&terminal);
        assert!(
            rows.iter().any(|row| row
                .contains("Resize to show the selected entry; Esc cancels.")),
            "the resize hint must be visible: {rows:?}"
        );
        assert!(
            !rows.iter().any(|row| row.contains("[x] [ ] only.txt")),
            "the hidden entry must not be rendered: {rows:?}"
        );

        assert_eq!(
            handle_key_with_visibility(
                &mut picker,
                key(KeyCode::Char(' ')),
                visible,
            ),
            PickerAction::Continue
        );
        assert!(picker.entries()[0].read);
        assert_eq!(
            handle_key_with_visibility(
                &mut picker,
                key(KeyCode::Enter),
                visible,
            ),
            PickerAction::Continue
        );
        assert!(picker.entries()[0].read);
        assert_eq!(
            handle_key_with_visibility(
                &mut picker,
                key(KeyCode::Down),
                visible,
            ),
            PickerAction::Continue
        );
        assert_eq!(
            picker.selected(),
            0,
            "Down must not move the selection while hidden"
        );
        assert_eq!(
            handle_key_with_visibility(
                &mut picker,
                key(KeyCode::Esc),
                visible,
            ),
            PickerAction::Cancel
        );

        // Enlarging restores the same selection and its input path.
        let backend = TestBackend::new(60, 11);
        let mut terminal = Terminal::new(backend).expect("terminal");
        let visible = draw_picker_test(&mut terminal, &picker);
        assert!(visible);
        let rows = frame_rows(&terminal);
        assert!(
            rows.iter().any(|row| row.contains("[x] [ ] only.txt")),
            "the previous selection must be visible after resizing: {rows:?}"
        );
        assert_eq!(
            handle_key_with_visibility(
                &mut picker,
                key(KeyCode::Char(' ')),
                visible,
            ),
            PickerAction::Continue
        );
        assert!(!picker.entries()[0].read);
        draw_picker_test(&mut terminal, &picker);
        let rows = frame_rows(&terminal);
        assert!(
            rows.iter().any(|row| row.contains("[ ] [ ] only.txt")),
            "Space must be usable after resizing: {rows:?}"
        );
        assert_eq!(
            handle_key_with_visibility(
                &mut picker,
                key(KeyCode::Enter),
                visible,
            ),
            PickerAction::Apply
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn picker_screen_shows_the_title_choices_and_both_columns() {
        let root = fixture();
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        picker.move_down();
        picker.toggle();
        picker.move_up();
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Char('e'))),
            PickerAction::Continue
        );
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        draw_picker_test(&mut terminal, &picker);
        let content: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(content.contains("Workspace Read permissions"));
        assert!(content.contains("[x] [x] private.txt"));
        assert!(content.contains("[ ] [ ] public.txt"));
        assert!(
            content
                .contains("Edit grants exact files only; commands are off.")
        );
        assert!(
            content.contains("Applying starts a fresh scoped conversation.")
        );
        assert!(content.contains("Enter start"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edit_requires_read_and_unchecking_read_clears_edit() {
        let root = fixture();
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        let public = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "public.txt")
            .expect("public row");
        picker.selected = public;
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Char('e'))),
            PickerAction::Continue
        );
        assert!(picker.entries()[public].edit);
        assert_eq!(picker.edit_count(), 1);
        let grant = picker.edit_grant().expect("grant");
        assert_eq!(grant.rules().len(), 1);
        assert_eq!(grant.rules()[0].path.as_str(), "public.txt");

        // Unchecking Read clears Edit on the same row.
        picker.toggle();
        assert!(!picker.entries()[public].read);
        assert!(!picker.entries()[public].edit);
        assert_eq!(picker.edit_count(), 0);
        assert!(picker.edit_grant().expect("empty grant").is_empty());
        // Re-checking Read does not restore the cleared Edit grant.
        picker.toggle();
        assert!(picker.entries()[public].read);
        assert!(!picker.entries()[public].edit);
        assert!(picker.edit_grant().expect("grant still empty").is_empty());

        // Edit on a Read-denied row is refused with a message and no change.
        let private = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "private.txt")
            .expect("private row");
        picker.selected = private;
        picker.toggle();
        assert!(!picker.entries()[private].read);
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Char('e'))),
            PickerAction::Continue
        );
        assert!(!picker.entries()[private].edit);
        assert_eq!(
            picker.notice(),
            Some("Edit requires Read; allow Read first.")
        );
        assert!(picker.edit_grant().expect("grant empty").is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn folder_edit_is_mixed_for_descendant_grants_and_folder_toggle_refuses() {
        let root = fixture();
        fs::create_dir(root.join("src")).expect("src");
        fs::write(root.join("src").join("a.txt"), b"a").expect("a");
        fs::write(root.join("src").join("b.txt"), b"b").expect("b");
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        let src = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "src")
            .expect("src folder");
        picker.selected = src;
        // A folder itself cannot be granted Edit.
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Char('e'))),
            PickerAction::Continue
        );
        assert_eq!(
            picker.notice(),
            Some(
                "Edit grants exact files only; open the folder and grant its files."
            )
        );
        assert!(picker.edit_grant().expect("empty").is_empty());
        assert!(!picker.entries()[src].edit_mixed);

        assert!(picker.open_selected());
        picker.selected = 0;
        assert_eq!(
            handle_key(&mut picker, key(KeyCode::Char('e'))),
            PickerAction::Continue
        );
        assert!(picker.entries()[0].edit);
        assert!(picker.go_parent());
        let src = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "src")
            .expect("src folder");
        assert!(!picker.entries()[src].edit);
        assert!(picker.entries()[src].edit_mixed);
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        draw_picker_test(&mut terminal, &picker);
        let rows = frame_rows(&terminal);
        assert!(
            rows.iter().any(|row| row.contains("[x] [-] src/")),
            "the folder's Edit column must show mixed: {rows:?}"
        );

        // Denying the folder for Read also clears the descendant Edit grant.
        picker.selected = src;
        picker.toggle();
        assert!(!picker.entries()[src].read);
        assert!(!picker.entries()[src].edit_mixed);
        assert!(picker.edit_grant().expect("cleared").is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn session_picker_seeds_and_merges_edit_grant_changes() {
        let root = fixture();
        let grant = PathGrant::from_files([WorkspaceRelativePath::parse(
            "public.txt",
        )
        .expect("public")]);
        let current = ReadPolicy::allow_all();
        let mut picker =
            PermissionsPicker::from_workspace_for_session_with_grant(
                &root, &current, &grant,
            )
            .expect("session picker");
        let public = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "public.txt")
            .expect("public row");
        let private = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "private.txt")
            .expect("private row");
        assert!(picker.entries()[public].edit);
        assert!(!picker.entries()[private].edit);
        assert!(
            picker
                .selection_from_changes(&current, &grant)
                .expect("unchanged")
                .is_none()
        );

        picker.selected = private;
        picker.toggle_edit();
        let selection = picker
            .selection_from_changes(&current, &grant)
            .expect("merge")
            .expect("changed selection");
        assert_eq!(selection.policy, current, "Edit does not change Read");
        assert_eq!(selection.edit_grant.rules().len(), 2);
        for path in ["public.txt", "private.txt"] {
            let target = WorkspaceRelativePath::parse(path).expect("path");
            assert!(matches!(
                selection.edit_grant.decide(&target, true),
                PermissionDecision::Allow
            ));
        }

        picker.toggle_edit();
        assert!(!picker.changed());
        assert!(
            picker
                .selection_from_changes(&current, &grant)
                .expect("restored")
                .is_none()
        );

        // Unchecking Read on the seeded grant clears it from the merge.
        picker.selected = public;
        picker.toggle();
        let selection = picker
            .selection_from_changes(&current, &grant)
            .expect("merge")
            .expect("changed selection");
        assert!(selection.edit_grant.is_empty());
        assert!(matches!(
            selection.policy.decide(
                &WorkspaceRelativePath::parse("public.txt").expect("path"),
                true
            ),
            PermissionDecision::Deny { .. }
        ));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn restoring_ancestor_read_does_not_resurrect_seeded_descendant_edit() {
        let root = fixture();
        fs::create_dir(root.join("src")).expect("src");
        fs::write(root.join("src").join("a.txt"), b"a").expect("a");
        let current = ReadPolicy::allow_all();
        let grant =
            PathGrant::from_files([
                WorkspaceRelativePath::parse("src/a.txt").expect("path")
            ]);
        let mut picker =
            PermissionsPicker::from_workspace_for_session_with_grant(
                &root, &current, &grant,
            )
            .expect("session picker");
        let src = picker
            .entries()
            .iter()
            .position(|entry| entry.name == "src")
            .expect("src folder");
        assert!(picker.entries()[src].edit_mixed);
        picker.selected = src;
        picker.toggle();
        assert!(!picker.entries()[src].read);
        assert!(!picker.entries()[src].edit_mixed);
        assert!(picker.edit_grant().expect("cleared").is_empty());

        // Re-checking Read restores no Edit grant: the seeded descendant rule
        // was cleared by the Read revoke and must stay cleared.
        picker.toggle();
        assert!(picker.entries()[src].read);
        assert!(!picker.entries()[src].edit_mixed);
        assert!(picker.edit_grant().expect("still cleared").is_empty());
        let selection = picker
            .selection_from_changes(&current, &grant)
            .expect("merge")
            .expect("the cleared grant is still a change");
        assert_eq!(selection.policy, current);
        assert!(selection.edit_grant.is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_picker_with_no_files_still_returns_an_allow_policy() {
        let root = std::env::temp_dir()
            .join(super::super::unique_scratch_name("permissions-empty"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("workspace");
        let mut picker =
            PermissionsPicker::from_workspace(&root).expect("picker");
        assert!(picker.entries().is_empty());
        let policy = picker.policy().expect("policy");
        assert_eq!(policy.root_rule(), PermissionRule::Allow);
        assert!(policy.rules().is_empty());
        let layout = picker_layout(Rect::new(0, 0, 60, 9), &picker);
        assert!(layout.selected_visible);
        assert_eq!(
            handle_key_with_visibility(
                &mut picker,
                key(KeyCode::Enter),
                layout.selected_visible,
            ),
            PickerAction::Apply
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn picker_read_policy_keeps_unchecked_files_as_exact_denies() {
        // The policy is the shared value the scoped session consumes; this
        // direct check pins the root Allow + exact Deny shape without the TUI.
        let policy = ReadPolicy::new(
            PermissionRule::Allow,
            [siralos_core::tool::permission::ReadRule {
                path: WorkspaceRelativePath::parse("private.txt")
                    .expect("path"),
                scope: ReadRuleScope::File,
                rule: PermissionRule::Deny,
            }],
        );
        assert_eq!(policy.root_rule(), PermissionRule::Allow);
        assert_eq!(policy.rules().len(), 1);
    }
}
