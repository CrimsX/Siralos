//! Infrastructure and adapter ownership for Siralos.
//!
//! `siralos-adapters` implements infrastructure behind the domain-neutral
//! contracts owned by `siralos-core`. R1 establishes only the ownership
//! boundary plus the small domain-neutral pieces that prove it; the
//! TypeScript implementation remains the behavioral migration oracle for
//! everything else, and no stub is preferred over a truthful boundary.
//!
//! Adapters may depend on core; core must never depend on adapters
//! (enforced by `npm run check:rust`).

pub mod atomic;
pub mod build_identity;
pub mod config;
mod credential_shape;
pub mod language;
pub mod lockfile;
pub mod module;
pub mod observed_write;
pub mod paths;
pub mod process;
pub mod provider;
pub mod recovery;
pub mod reference;
pub mod replay_store;
pub mod research;
pub mod self_activate;
pub mod self_build;
pub mod self_failure;
pub mod skills_loader;
pub mod threads;
pub mod tool;
pub mod ui_feeds;
pub mod user_config;
pub mod workspace;
pub mod workspace_config;

pub use paths::state_dir;
#[cfg(windows)]
pub use tool::outside_read::OutsidePathResolver;

/// Test-only helpers shared by this crate's test modules.
///
/// `#[cfg(test)]`-gated: no production build contains this, so nothing here
/// widens the crate's real surface, and a test-only module is outside the
/// reachability census by construction.
#[cfg(test)]
pub(crate) mod test_support {
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// A process-local nonce for scratch names.
    ///
    /// One counter for the whole test binary: the five call sites used to keep
    /// separate counters, which made the *values* differ between modules but
    /// never collided, because each site prefixes its own name. Uniqueness is
    /// what the callers rely on, and a shared counter preserves it.
    #[must_use]
    pub(crate) fn unique() -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

    /// Create a directory link for tests, falling back to a junction on Windows.
    ///
    /// Windows first tries a symbolic link and then `mklink /J` through `cmd`
    /// when the account lacks the symlink privilege. Unix uses `symlink`;
    /// other platforms report failure.
    pub(crate) fn make_link(target: &Path, link: &Path) -> bool {
        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_dir(target, link).is_ok() {
                return true;
            }
            let (Some(link), Some(target)) = (link.to_str(), target.to_str())
            else {
                return false;
            };
            use std::os::windows::process::CommandExt as _;
            let command = format!("mklink /J \"{link}\" \"{target}\"");
            std::process::Command::new("cmd")
                .arg("/C")
                .raw_arg(command)
                .status()
                .is_ok_and(|status| status.success())
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = (target, link);
            false
        }
    }
}
