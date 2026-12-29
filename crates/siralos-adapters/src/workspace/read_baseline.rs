//! Per-session read baselines for the built-in mutation tools.
//!
//! A successful text read records the canonical target path and the
//! SHA-256 of the complete bytes the host read. `edit` refuses an
//! existing target when that baseline is absent or the current bytes no
//! longer match it. The cache is advisory correctness state, not
//! authority: evicting or clearing an entry can only require another
//! read, never bypass a permission or approval check.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

/// Maximum retained baselines in one session.
pub(crate) const MAX_READ_BASELINES: usize = 256;

/// Result of comparing one current file digest with its read baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadBaselineState {
    /// No read has been recorded for this canonical path.
    Missing,
    /// The current bytes match the recorded read.
    Current,
    /// A read exists but the current bytes differ.
    Stale,
}

/// Shared bounded baselines for one session.
#[derive(Clone, Default)]
pub struct ReadBaselines {
    entries: Arc<Mutex<BTreeMap<PathBuf, String>>>,
}

impl ReadBaselines {
    /// Create one empty baseline set.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Drop every baseline. The next edit requires a fresh read.
    pub fn clear(&self) {
        self.lock().clear();
    }

    /// Record one successful read of `path` over `sha256` bytes.
    ///
    /// When the bound is reached, deterministic path ordering evicts
    /// the first target. Eviction only forces another read.
    pub(crate) fn record(&self, path: &Path, sha256: &str) {
        let mut entries = self.lock();
        if !entries.contains_key(path) && entries.len() >= MAX_READ_BASELINES {
            entries.pop_first();
        }
        entries.insert(path.to_path_buf(), sha256.to_owned());
    }

    /// Compare the current digest against the last read for `path`.
    pub(crate) fn check(
        &self,
        path: &Path,
        sha256: &str,
    ) -> ReadBaselineState {
        match self.lock().get(path) {
            None => ReadBaselineState::Missing,
            Some(recorded) if recorded == sha256 => ReadBaselineState::Current,
            Some(_) => ReadBaselineState::Stale,
        }
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<PathBuf, String>> {
        self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_READ_BASELINES, ReadBaselineState, ReadBaselines};
    use std::path::Path;

    #[test]
    fn baselines_record_check_and_clear() {
        let baselines = ReadBaselines::new();
        let path = Path::new("C:/work/a.txt");
        assert_eq!(baselines.check(path, "a"), ReadBaselineState::Missing);
        baselines.record(path, "a");
        assert_eq!(baselines.check(path, "a"), ReadBaselineState::Current);
        assert_eq!(baselines.check(path, "b"), ReadBaselineState::Stale);
        baselines.record(path, "b");
        assert_eq!(baselines.check(path, "b"), ReadBaselineState::Current);
        baselines.clear();
        assert_eq!(baselines.check(path, "b"), ReadBaselineState::Missing);
    }

    #[test]
    fn baselines_are_bounded_and_eviction_forces_a_read() {
        let baselines = ReadBaselines::new();
        for index in 0..=MAX_READ_BASELINES {
            let path = format!("C:/work/{index:03}.txt");
            baselines.record(Path::new(&path), "digest");
        }
        assert_eq!(
            baselines.check(Path::new("C:/work/000.txt"), "digest"),
            ReadBaselineState::Missing
        );
        assert_eq!(
            baselines.check(Path::new("C:/work/001.txt"), "digest"),
            ReadBaselineState::Current
        );
    }
}
