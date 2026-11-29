//! Desktop layout preferences beside the trusted user configuration.
//!
//! One bounded token file lives under `~/.siralos/desktop-layout/`, keyed by a
//! single host layout token. The layout has no profile dimension any more
//! (ADR 0045 S4): there is one desktop, one saved width, and no identity to
//! derive it from. Each write replaces that token through the shared atomic
//! writer: before replacement it checks the existing bytes (or their absence).
//! The check narrows, but does not eliminate, a simultaneous replacement. The
//! file is presentation state: it grants no authority and never participates in
//! Host composition or the shared tool loop.
//!
//! Files left behind by the retired per-profile keying — `<digest>.width` under
//! the same directory — are **orphans**: the product never reads, rewrites, or
//! deletes what it cannot verify, so they stay exactly as they are.

use std::path::{Path, PathBuf};

use siralos_adapters::atomic::{AtomicWriteFailure, stage_atomic};
use siralos_adapters::lockfile::DeclaredLayout;
use siralos_adapters::paths::state_dir;
use siralos_adapters::workspace::fs::{
    BoundedFileRead, read_complete_file_bounded,
};

const LAYOUT_DIR: &str = "desktop-layout";
const TOKEN_SUFFIX: &str = ".width";
const MAX_TOKEN_BYTES: usize = 16;

/// The single host layout token: the file stem the store owns.
///
/// The value is unchanged from the constant this replaced, so a width already
/// saved on this machine keeps working. What changed is what it means: it is a
/// layout key, not an identity derived from a composition, and no caller can
/// pass another one. Digest-named files from the retired per-profile keying are
/// never enumerated, read, or removed.
const HOST_LAYOUT_TOKEN: &str = "host-default";

/// The two widths the built-in Tool Failures pane supports in this slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FailuresWidth {
    /// The current built-in width (348 px).
    Narrow,
    /// One wider width (468 px) that trades conversation width for failures.
    Wide,
}

impl FailuresWidth {
    /// Stable token written to the per-Profile file.
    pub(crate) fn token(self) -> &'static str {
        match self {
            Self::Narrow => "narrow",
            Self::Wide => "wide",
        }
    }

    /// Parse one stored token, refusing anything outside this slice.
    fn from_token(token: &str) -> Option<Self> {
        match token {
            "narrow" => Some(Self::Narrow),
            "wide" => Some(Self::Wide),
            _ => None,
        }
    }

    /// The other supported width.
    pub(crate) fn toggled(self) -> Self {
        match self {
            Self::Narrow => Self::Wide,
            Self::Wide => Self::Narrow,
        }
    }

    /// The button label that moves to the other width.
    pub(crate) fn toggle_label(self) -> &'static str {
        match self {
            Self::Narrow => "Wider",
            Self::Wide => "Narrower",
        }
    }

    /// The width name used in local status notes.
    pub(crate) fn description(self) -> &'static str {
        match self {
            Self::Narrow => "narrow",
            Self::Wide => "wide",
        }
    }
}

/// The pane geometry for one supported width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PaneGeometry {
    /// Conversation pane width.
    pub(crate) chat_width: i32,
    /// Tool Failures pane left edge.
    pub(crate) failures_x: i32,
    /// Tool Failures pane width.
    pub(crate) failures_width: i32,
}

/// The fixed client width the two-pane geometry is computed against.
pub(crate) const WINDOW_WIDTH: i32 = 980;
const PANE_MARGIN: i32 = 12;
const PANE_GAP: i32 = 12;

/// Compute the two-pane geometry without opening a window.
pub(crate) const fn geometry(width: FailuresWidth) -> PaneGeometry {
    let failures_width = match width {
        FailuresWidth::Narrow => 348,
        FailuresWidth::Wide => 468,
    };
    PaneGeometry {
        chat_width: WINDOW_WIDTH - PANE_MARGIN * 2 - PANE_GAP - failures_width,
        failures_x: WINDOW_WIDTH - PANE_MARGIN - failures_width,
        failures_width,
    }
}

/// The bounded host layout store.
///
/// The store carries no loaded map: every read and write targets the one token
/// file this build owns.
pub(crate) struct LayoutStore {
    root: Option<PathBuf>,
}

impl LayoutStore {
    /// Load the store from the trusted user state directory.
    ///
    /// Nothing is created until a write; a missing directory is an ordinary
    /// default-width read.
    pub(crate) fn load_default() -> Self {
        Self {
            root: state_dir().ok().map(|directory| directory.join(LAYOUT_DIR)),
        }
    }

    /// A store rooted at an explicit directory (tests only).
    #[cfg(test)]
    pub(crate) fn at(root: PathBuf) -> Self {
        Self { root: Some(root) }
    }

    /// Read the saved width. `Ok(None)` is the absent token (default width);
    /// an unreadable or unsupported token is an error and is never treated as
    /// permission to overwrite it.
    pub(crate) fn read_width(&self) -> Result<Option<FailuresWidth>, String> {
        let root = self.root.as_ref().ok_or_else(|| {
            "the trusted user state directory could not be resolved".to_owned()
        })?;
        let path = root.join(layout_file_name());
        match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(None)
            }
            Err(_) => {
                Err("the saved layout token could not be inspected".to_owned())
            }
            Ok(metadata)
                if metadata.file_type().is_symlink()
                    || !metadata.is_file() =>
            {
                Err("the saved layout token must be a regular file".to_owned())
            }
            Ok(_) => {
                let bytes = read_token(&path)?;
                Ok(Some(parse_token(&bytes)?))
            }
        }
    }

    /// Read the declared layout exactly as stored.
    ///
    /// The declaration is the file's exact bytes, so the returned digest is
    /// the SHA-256 of what is on disk rather than of the parsed width: a
    /// trailing newline or any other byte a hand-edit introduced is part of
    /// the identity the advisory lock binds. `Ok(None)` is the absent
    /// declaration (including an unresolvable user state directory, where no
    /// file can have been saved); an unreadable, oversize, non-regular, or
    /// unsupported token is an error and never a silent absence.
    ///
    /// # Errors
    ///
    /// Returns a bounded diagnostic when the token cannot be inspected or
    /// read, or the stored token is not a width this build understands.
    pub(crate) fn declared_layout(
        &self,
    ) -> Result<Option<DeclaredLayout>, String> {
        let Some(root) = self.root.as_ref() else {
            return Ok(None);
        };
        let path = root.join(layout_file_name());
        match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(None)
            }
            Err(_) => {
                Err("the saved layout token could not be inspected".to_owned())
            }
            Ok(metadata)
                if metadata.file_type().is_symlink()
                    || !metadata.is_file() =>
            {
                Err("the saved layout token must be a regular file".to_owned())
            }
            Ok(_) => {
                let bytes = read_token(&path)?;
                // A token this build does not understand is refused rather
                // than bound: the lock never records bytes it cannot read.
                let _ = parse_token(&bytes)?;
                Ok(Some(DeclaredLayout {
                    digest: siralos_core::identity::sha256_hex(&bytes),
                    path,
                }))
            }
        }
    }

    /// Replace the width token.
    ///
    /// Before replacement, `commit_if_digest` checks the existing bytes it
    /// observed (`commit_if_absent` checks their absence). This narrows an
    /// ordinary write race; the final pathname replacement is not
    /// identity-bound. No other file in the directory is touched, so an
    /// orphaned legacy token stays exactly as it was.
    ///
    /// # Errors
    ///
    /// Returns a bounded diagnostic when an existing token is unreadable or
    /// invalid, the directory cannot be created, or the replacement cannot be
    /// committed after the pre-replacement check.
    pub(crate) fn save_width(
        &self,
        width: FailuresWidth,
    ) -> Result<(), String> {
        let root = self.root.as_ref().ok_or_else(|| {
            "the trusted user state directory could not be resolved".to_owned()
        })?;
        let file_name = layout_file_name();
        let path = root.join(&file_name);
        let existing = match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => {
                return Err(
                    "the saved layout token could not be inspected".to_owned()
                );
            }
            Ok(metadata)
                if metadata.file_type().is_symlink()
                    || !metadata.is_file() =>
            {
                return Err("the saved layout token must be a regular file; \
                     refusing symlink or special file"
                    .to_owned());
            }
            Ok(_) => {
                let bytes = read_token(&path)?;
                // Refuse to replace a token this slice does not understand.
                let _ = parse_token(&bytes)?;
                Some(bytes)
            }
        };
        std::fs::create_dir_all(root).map_err(|_| {
            "the trusted user state directory could not be created".to_owned()
        })?;
        let staged = stage_atomic(
            root,
            &file_name,
            "desktop-layout",
            width.token().as_bytes(),
            Some(0o600),
        )
        .map_err(|error| error.to_string())?;
        let committed = match existing {
            Some(bytes) => {
                let digest = siralos_core::identity::sha256_hex(&bytes);
                staged.commit_if_digest(&digest)
            }
            None => staged.commit_if_absent(),
        };
        committed.map_err(|error| match error {
            AtomicWriteFailure::TargetChanged { .. } => {
                "the saved layout token changed concurrently; not saved"
                    .to_owned()
            }
            other => other.to_string(),
        })
    }
}

/// The one file name this store reads and writes.
///
/// The token is a compile-time constant, so no caller-supplied value can reach
/// the path and no separator can appear in it.
fn layout_file_name() -> String {
    format!("{HOST_LAYOUT_TOKEN}{TOKEN_SUFFIX}")
}

fn read_token(path: &Path) -> Result<Vec<u8>, String> {
    match read_complete_file_bounded(path, MAX_TOKEN_BYTES) {
        BoundedFileRead::Complete(bytes) => Ok(bytes),
        BoundedFileRead::TooLarge => Err(format!(
            "the saved layout token exceeds the {MAX_TOKEN_BYTES}-byte bound"
        )),
        BoundedFileRead::NotReadable | BoundedFileRead::IoError(_) => {
            Err("the saved layout token could not be read".to_owned())
        }
    }
}

fn parse_token(bytes: &[u8]) -> Result<FailuresWidth, String> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| "the saved layout token is not UTF-8".to_owned())?;
    FailuresWidth::from_token(text.trim())
        .ok_or_else(|| "the saved layout token is not supported".to_owned())
}

#[cfg(test)]
mod tests {
    use super::{FailuresWidth, LayoutStore, PaneGeometry, geometry};
    use std::fs::{create_dir_all, read, remove_dir_all, write};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch(label: &str) -> PathBuf {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "siralos-desktop-layout-{label}-{}-{nonce}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn digest(byte: char) -> String {
        byte.to_string().repeat(64)
    }

    /// The one file the store owns. Spelled out on purpose: this pins the
    /// on-disk name the upgrade path depends on.
    fn layout_path(directory: &std::path::Path) -> PathBuf {
        directory.join("host-default.width")
    }

    #[test]
    fn the_saved_width_survives_reopening() {
        let directory = scratch("reopen");
        create_dir_all(&directory).expect("directory");
        let store = LayoutStore::at(directory.clone());

        assert_eq!(store.read_width().expect("missing"), None);
        store.save_width(FailuresWidth::Wide).expect("save wide");
        store.save_width(FailuresWidth::Narrow).expect("save narrow");

        let reopened = LayoutStore::at(directory.clone());
        assert_eq!(
            reopened.read_width().expect("width"),
            Some(FailuresWidth::Narrow),
            "the second save replaced the one host token",
        );
        assert!(layout_path(&directory).is_file());
        let _ = remove_dir_all(directory);
    }

    #[test]
    fn an_orphaned_legacy_token_is_never_read_rewritten_or_deleted() {
        // Exactly the state an upgrade finds: a width saved under the retired
        // per-profile keying, named by a digest. The store owns a different
        // file, so the orphan is neither evidence nor a blocker.
        let directory = scratch("orphan");
        create_dir_all(&directory).expect("directory");
        let orphan = directory.join(format!("{}.width", digest('a')));
        write(&orphan, b"wide").expect("legacy token");

        let store = LayoutStore::at(directory.clone());
        assert_eq!(
            store.read_width().expect("read"),
            None,
            "a legacy digest-named token is not the host layout",
        );
        store.save_width(FailuresWidth::Narrow).expect("save");
        assert_eq!(
            read(&orphan).expect("orphan bytes"),
            b"wide",
            "the orphan keeps its exact bytes",
        );
        assert_eq!(
            read(layout_path(&directory)).expect("host token"),
            b"narrow",
        );
        let _ = remove_dir_all(directory);
    }

    #[test]
    fn absence_is_the_default_and_reading_does_not_create_the_directory() {
        let directory = scratch("absent");
        let layout_root = directory.join("desktop-layout");
        let store = LayoutStore::at(layout_root.clone());
        assert_eq!(store.read_width().expect("missing"), None);
        assert!(!layout_root.exists());
        let _ = remove_dir_all(directory);
    }

    #[test]
    fn an_invalid_existing_token_is_refused_and_never_overwritten() {
        let directory = scratch("invalid");
        create_dir_all(&directory).expect("directory");
        let store = LayoutStore::at(directory.clone());
        let path = layout_path(&directory);
        write(&path, b"not-a-width").expect("layout token");

        assert!(store.read_width().is_err());
        assert!(store.save_width(FailuresWidth::Wide).is_err());
        assert_eq!(read(&path).expect("unchanged"), b"not-a-width");
        let _ = remove_dir_all(directory);
    }

    #[test]
    fn an_oversized_or_non_regular_token_is_refused() {
        let directory = scratch("oversized");
        create_dir_all(&directory).expect("directory");
        let store = LayoutStore::at(directory.clone());
        let path = layout_path(&directory);
        write(&path, vec![b'x'; 17]).expect("oversized token");

        assert!(store.read_width().is_err());
        assert!(store.save_width(FailuresWidth::Wide).is_err());
        assert_eq!(read(&path).expect("unchanged").len(), 17);
        let _ = remove_dir_all(directory);
    }

    #[test]
    fn the_store_targets_one_fixed_file_name() {
        let directory = scratch("identity");
        create_dir_all(&directory).expect("directory");
        let store = LayoutStore::at(directory.clone());
        store.save_width(FailuresWidth::Wide).expect("save");
        // The token is a compile-time constant, so the only file the store can
        // create is the one below; nothing caller-supplied reaches the path.
        assert_eq!(
            std::fs::read_dir(&directory)
                .expect("read dir")
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
            vec![format!("{}.width", "host-default")],
        );
        let _ = remove_dir_all(directory);
    }

    #[test]
    fn the_declared_layout_digest_is_the_exact_stored_bytes() {
        let directory = scratch("declared");
        create_dir_all(&directory).expect("directory");
        let store = LayoutStore::at(directory.clone());
        assert_eq!(
            store.declared_layout().expect("absent"),
            None,
            "an absent token declares nothing",
        );
        store.save_width(FailuresWidth::Wide).expect("save");
        let declared = store
            .declared_layout()
            .expect("declared")
            .expect("a saved token is a declaration");
        assert_eq!(
            declared.digest,
            siralos_core::identity::sha256_hex(b"wide"),
            "the digest covers exactly the stored bytes",
        );
        assert_eq!(declared.path, layout_path(&directory));
        // A byte the parser tolerates is still part of the binding: the
        // declaration is the file, not the parsed width.
        write(&declared.path, b"wide\n").expect("padded token");
        let padded = store
            .declared_layout()
            .expect("declared")
            .expect("still a regular token");
        assert_eq!(
            padded.digest,
            siralos_core::identity::sha256_hex(b"wide\n"),
        );
        assert_ne!(padded.digest, declared.digest);
        // A token this build does not understand is refused, never bound.
        write(&declared.path, b"gigantic").expect("unsupported token");
        assert!(store.declared_layout().is_err());
        let _ = remove_dir_all(directory);
    }

    #[test]
    fn the_two_widths_have_non_overlapping_pane_geometry() {
        assert_eq!(
            geometry(FailuresWidth::Narrow),
            PaneGeometry {
                chat_width: 596,
                failures_x: 620,
                failures_width: 348
            }
        );
        assert_eq!(
            geometry(FailuresWidth::Wide),
            PaneGeometry {
                chat_width: 476,
                failures_x: 500,
                failures_width: 468
            }
        );
        for width in [FailuresWidth::Narrow, FailuresWidth::Wide] {
            let pane = geometry(width);
            assert_eq!(
                12 + pane.chat_width + 12,
                pane.failures_x,
                "the gap stays 12 px"
            );
            assert_eq!(
                pane.failures_x + pane.failures_width,
                980 - 12,
                "the right margin stays 12 px"
            );
            assert_eq!(width.toggled().toggled(), width);
        }
    }
}
