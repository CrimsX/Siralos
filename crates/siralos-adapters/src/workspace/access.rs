//! Runtime workspace read/write whitelist shared by the file tools.

use std::sync::{Arc, RwLock};

use siralos_core::tool::permission::{PermissionMode, WorkspaceWhitelist};
use siralos_core::workspace::path::WorkspaceRelativePath;

use crate::workspace::fs::is_case_insensitive_platform;

/// Shared session-scoped workspace whitelist.
///
/// Clones share one policy so a runtime `/permissions` change immediately
/// affects every already-constructed workspace tool. The default is the whole
/// workspace; the first positive entry narrows the sets.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceAccess {
    inner: Arc<RwLock<AccessState>>,
}

#[derive(Debug, Default)]
struct AccessState {
    mode: PermissionMode,
    whitelist: WorkspaceWhitelist,
}

impl WorkspaceAccess {
    /// Start with the whole workspace readable and writable.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the read whitelist permits one workspace-relative path.
    #[must_use]
    pub fn allows_read(&self, relative: &str) -> bool {
        let state = self.inner.read().unwrap_or_else(|p| p.into_inner());
        state.mode == PermissionMode::FullAccess
            || state
                .whitelist
                .allows_read(relative, is_case_insensitive_platform())
    }

    /// Whether the write whitelist permits one workspace-relative path.
    #[must_use]
    pub fn allows_write(&self, relative: &str) -> bool {
        let state = self.inner.read().unwrap_or_else(|p| p.into_inner());
        state.mode == PermissionMode::FullAccess
            || state
                .whitelist
                .allows_write(relative, is_case_insensitive_platform())
    }

    /// Set the live permission mode.
    pub fn set_mode(&self, mode: PermissionMode) {
        self.inner.write().unwrap_or_else(|p| p.into_inner()).mode = mode;
    }

    /// Current live permission mode.
    #[must_use]
    pub fn mode(&self) -> PermissionMode {
        self.inner.read().unwrap_or_else(|p| p.into_inner()).mode
    }

    /// Whether host-wide full access is active.
    #[must_use]
    pub fn is_full_access(&self) -> bool {
        self.mode() == PermissionMode::FullAccess
    }

    /// Add one positive read entry.
    pub fn allow_read(&self, path: &str, folder: bool) -> Result<(), String> {
        let path = WorkspaceRelativePath::parse(path)
            .map_err(|error| error.to_string())?;
        let mut state = self.inner.write().unwrap_or_else(|p| p.into_inner());
        state.whitelist.allow_read(path, folder);
        Ok(())
    }

    /// Add one positive write entry and its implied read entry.
    pub fn allow_write(&self, path: &str, folder: bool) -> Result<(), String> {
        let path = WorkspaceRelativePath::parse(path)
            .map_err(|error| error.to_string())?;
        let mut state = self.inner.write().unwrap_or_else(|p| p.into_inner());
        state.whitelist.allow_write(path, folder);
        Ok(())
    }

    /// Restore the whole-workspace defaults.
    pub fn reset(&self) {
        let mut state = self.inner.write().unwrap_or_else(|p| p.into_inner());
        state.whitelist.reset();
    }

    /// Detached snapshot for `/permissions` rendering.
    #[must_use]
    pub fn snapshot(&self) -> WorkspaceWhitelist {
        self.inner.read().unwrap_or_else(|p| p.into_inner()).whitelist.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::WorkspaceAccess;

    #[test]
    fn shared_access_narrows_writes_imply_reads_and_resets() {
        let access = WorkspaceAccess::new();
        let clone = access.clone();
        assert!(clone.allows_read("src/main.rs"));
        assert!(clone.allows_write("src/main.rs"));
        access.allow_write("src", true).expect("write entry");
        assert!(clone.allows_write("src/main.rs"));
        assert!(clone.allows_read("src/main.rs"));
        assert!(!clone.allows_write("docs/readme.md"));
        assert!(clone.allows_read("src/main.rs"));
        access.allow_read("docs/readme.md", false).expect("read entry");
        assert!(clone.allows_read("docs/readme.md"));
        assert!(!clone.allows_write("docs/readme.md"));
        assert!(!access.allow_read("../outside", false).is_ok());
        assert_eq!(access.snapshot().read_entries().len(), 2);
        access.reset();
        assert!(clone.allows_write("docs/readme.md"));
    }

    #[test]
    fn full_access_bypasses_a_narrowed_whitelist_and_restores_it() {
        use siralos_core::tool::PermissionMode;

        let access = WorkspaceAccess::new();
        let clone = access.clone();
        access.allow_write("src", true).expect("write entry");
        assert!(!clone.allows_write("docs/readme.md"));
        access.set_mode(PermissionMode::FullAccess);
        assert!(clone.is_full_access());
        assert!(clone.allows_read("docs/readme.md"));
        assert!(clone.allows_write("docs/readme.md"));
        assert!(clone.allows_read("../outside"));
        assert_eq!(access.snapshot().read_entries().len(), 1);
        access.set_mode(PermissionMode::Default);
        assert!(!clone.is_full_access());
        assert!(!clone.allows_write("docs/readme.md"));
        assert!(clone.allows_write("src/main.rs"));
    }
}
