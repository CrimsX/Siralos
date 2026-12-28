//! Runtime workspace read/write whitelist shared by the file tools.

use std::sync::{Arc, RwLock};

use siralos_core::tool::permission::WorkspaceWhitelist;
use siralos_core::workspace::path::WorkspaceRelativePath;

use crate::workspace::fs::is_case_insensitive_platform;

/// Shared session-scoped workspace whitelist.
///
/// Clones share one policy so a runtime `/permissions` change immediately
/// affects every already-constructed workspace tool. The default is the whole
/// workspace; the first positive entry narrows the sets.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceAccess {
    inner: Arc<RwLock<WorkspaceWhitelist>>,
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
        let whitelist = self.inner.read().unwrap_or_else(|p| p.into_inner());
        whitelist.allows_read(relative, is_case_insensitive_platform())
    }

    /// Whether the write whitelist permits one workspace-relative path.
    #[must_use]
    pub fn allows_write(&self, relative: &str) -> bool {
        let whitelist = self.inner.read().unwrap_or_else(|p| p.into_inner());
        whitelist.allows_write(relative, is_case_insensitive_platform())
    }

    /// Add one positive read entry.
    pub fn allow_read(&self, path: &str, folder: bool) -> Result<(), String> {
        let path = WorkspaceRelativePath::parse(path)
            .map_err(|error| error.to_string())?;
        let mut whitelist =
            self.inner.write().unwrap_or_else(|p| p.into_inner());
        whitelist.allow_read(path, folder);
        Ok(())
    }

    /// Add one positive write entry and its implied read entry.
    pub fn allow_write(&self, path: &str, folder: bool) -> Result<(), String> {
        let path = WorkspaceRelativePath::parse(path)
            .map_err(|error| error.to_string())?;
        let mut whitelist =
            self.inner.write().unwrap_or_else(|p| p.into_inner());
        whitelist.allow_write(path, folder);
        Ok(())
    }

    /// Restore the whole-workspace defaults.
    pub fn reset(&self) {
        let mut whitelist =
            self.inner.write().unwrap_or_else(|p| p.into_inner());
        whitelist.reset();
    }

    /// Detached snapshot for `/permissions` rendering.
    #[must_use]
    pub fn snapshot(&self) -> WorkspaceWhitelist {
        self.inner.read().unwrap_or_else(|p| p.into_inner()).clone()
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
}
