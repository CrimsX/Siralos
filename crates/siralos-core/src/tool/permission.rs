//! Session filesystem permission mode and workspace whitelist.
//!
//! File-tool containment, whitelist checks, and the explicit FullAccess mode
//! live in adapters; this module owns only the shared vocabulary.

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

#[cfg(test)]
mod tests {
    use super::{PermissionMode, WorkspaceWhitelist};
    use crate::workspace::path::WorkspaceRelativePath;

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
