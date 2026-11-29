//! Per-Profile desktop layout preferences beside the trusted user configuration.
//!
//! One bounded token file per resolved effective Profile lives under
//! `~/.siralos/desktop-layout/`. Each write replaces only that Profile's token
//! through the shared atomic writer: before replacement it checks the existing
//! bytes (or their absence). Two windows bound to different Profiles use
//! different files and cannot erase each other. The check narrows, but does not
//! eliminate, a simultaneous same-Profile replacement. The file is presentation
//! state: it grants no authority and never participates in Host composition or
//! the shared tool loop.

use std::path::{Path, PathBuf};

use siralos_adapters::atomic::{AtomicWriteFailure, stage_atomic};
use siralos_adapters::lockfile::DeclaredLayout;
use siralos_adapters::paths::state_dir;
use siralos_adapters::workspace::fs::{
    BoundedFileRead, read_complete_file_bounded,
};

use crate::session_worker::HOST_DEFAULT_PROFILE_IDENTITY;

const LAYOUT_DIR: &str = "desktop-layout";
const TOKEN_SUFFIX: &str = ".width";
const MAX_TOKEN_BYTES: usize = 16;
const MAX_IDENTITY_BYTES: usize = 64;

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

/// The bounded per-Profile layout store.
///
/// The store carries no loaded map: every read and write targets exactly the
/// resolved Profile's own file. Two stores opened before either writes can
/// therefore save different Profiles without replacing one another.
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

    /// Read one Profile's width. `Ok(None)` is the absent token (default
    /// width); an unreadable or unsupported token is an error and is never
    /// treated as permission to overwrite it.
    pub(crate) fn read_width(
        &self,
        identity: &str,
    ) -> Result<Option<FailuresWidth>, String> {
        let root = self.root.as_ref().ok_or_else(|| {
            "the trusted user state directory could not be resolved".to_owned()
        })?;
        let file_name = layout_file_name(identity)?;
        let path = root.join(file_name);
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

    /// Read one Profile's declared layout exactly as stored.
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
    /// Returns a bounded diagnostic when the identity is unsupported, the
    /// token cannot be inspected or read, or the stored token is not a width
    /// this build understands.
    pub(crate) fn declared_layout(
        &self,
        identity: &str,
    ) -> Result<Option<DeclaredLayout>, String> {
        let Some(root) = self.root.as_ref() else {
            return Ok(None);
        };
        let path = root.join(layout_file_name(identity)?);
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

    /// Replace one Profile's width token.
    ///
    /// Before replacement, `commit_if_digest` checks the existing bytes it
    /// observed (`commit_if_absent` checks their absence). This narrows an
    /// ordinary same-Profile write race; the final pathname replacement is not
    /// identity-bound. Other Profiles use other files and are untouched.
    ///
    /// # Errors
    ///
    /// Returns a bounded diagnostic when the identity is unsupported, an
    /// existing token is unreadable or invalid, the directory cannot be
    /// created, or the replacement cannot be committed after the
    /// pre-replacement check.
    pub(crate) fn save_width(
        &self,
        identity: &str,
        width: FailuresWidth,
    ) -> Result<(), String> {
        let root = self.root.as_ref().ok_or_else(|| {
            "the trusted user state directory could not be resolved".to_owned()
        })?;
        let file_name = layout_file_name(identity)?;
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

fn layout_file_name(identity: &str) -> Result<String, String> {
    let is_digest = identity.len() == MAX_IDENTITY_BYTES
        && identity
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    if identity != HOST_DEFAULT_PROFILE_IDENTITY && !is_digest {
        return Err(
            "the effective Profile identity is not a supported layout key"
                .to_owned(),
        );
    }
    Ok(format!("{identity}{TOKEN_SUFFIX}"))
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
    use crate::session_worker::HOST_DEFAULT_PROFILE_IDENTITY;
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

    #[test]
    fn the_saved_width_survives_reopening_per_profile() {
        let directory = scratch("reopen");
        create_dir_all(&directory).expect("directory");
        let store = LayoutStore::at(directory.clone());
        let wide_id = digest('a');
        let narrow_id = digest('b');

        assert_eq!(store.read_width(&wide_id).expect("missing"), None);
        store.save_width(&wide_id, FailuresWidth::Wide).expect("save wide");
        store
            .save_width(&narrow_id, FailuresWidth::Narrow)
            .expect("save narrow");
        store
            .save_width(HOST_DEFAULT_PROFILE_IDENTITY, FailuresWidth::Wide)
            .expect("save default");

        let reopened = LayoutStore::at(directory.clone());
        assert_eq!(
            reopened.read_width(&wide_id).expect("wide"),
            Some(FailuresWidth::Wide)
        );
        assert_eq!(
            reopened.read_width(&narrow_id).expect("narrow"),
            Some(FailuresWidth::Narrow)
        );
        assert_eq!(
            reopened
                .read_width(HOST_DEFAULT_PROFILE_IDENTITY)
                .expect("default"),
            Some(FailuresWidth::Wide)
        );
        assert!(directory.join(format!("{wide_id}.width")).is_file());
        assert!(directory.join(format!("{narrow_id}.width")).is_file());
        assert!(
            directory
                .join(format!("{HOST_DEFAULT_PROFILE_IDENTITY}.width"))
                .is_file()
        );

        let _ = remove_dir_all(directory);
    }

    #[test]
    fn two_stores_opened_before_either_write_keep_both_profiles() {
        let directory = scratch("two-stores");
        create_dir_all(&directory).expect("directory");
        let first = LayoutStore::at(directory.clone());
        let second = LayoutStore::at(directory.clone());
        let first_id = digest('c');
        let second_id = digest('d');

        first.save_width(&first_id, FailuresWidth::Wide).expect("first save");
        second
            .save_width(&second_id, FailuresWidth::Narrow)
            .expect("second save");

        let reopened = LayoutStore::at(directory.clone());
        assert_eq!(
            reopened.read_width(&first_id).expect("first"),
            Some(FailuresWidth::Wide)
        );
        assert_eq!(
            reopened.read_width(&second_id).expect("second"),
            Some(FailuresWidth::Narrow)
        );
        let _ = remove_dir_all(directory);
    }

    #[test]
    fn distinct_profile_identities_do_not_share_a_token() {
        // The interactive identity test proves two identically named effective
        // Profiles produce different digests; this proves the store keeps those
        // digests in separate files with independent widths.
        let directory = scratch("distinct");
        create_dir_all(&directory).expect("directory");
        let first = LayoutStore::at(directory.clone());
        let second = LayoutStore::at(directory.clone());
        let first_id = digest('e');
        let second_id = digest('f');

        first.save_width(&first_id, FailuresWidth::Wide).expect("wide");
        second.save_width(&second_id, FailuresWidth::Narrow).expect("narrow");

        let reopened = LayoutStore::at(directory.clone());
        assert_eq!(
            reopened.read_width(&first_id).expect("first"),
            Some(FailuresWidth::Wide)
        );
        assert_eq!(
            reopened.read_width(&second_id).expect("second"),
            Some(FailuresWidth::Narrow)
        );
        assert_ne!(
            reopened.read_width(&first_id).expect("first"),
            reopened.read_width(&second_id).expect("second")
        );
        let _ = remove_dir_all(directory);
    }

    #[test]
    fn absence_is_the_default_and_reading_does_not_create_the_directory() {
        let directory = scratch("absent");
        let layout_root = directory.join("desktop-layout");
        let store = LayoutStore::at(layout_root.clone());
        assert_eq!(store.read_width(&digest('a')).expect("missing"), None);
        assert!(!layout_root.exists());
        let _ = remove_dir_all(directory);
    }

    #[test]
    fn an_invalid_existing_token_is_refused_and_never_overwritten() {
        let directory = scratch("invalid");
        create_dir_all(&directory).expect("directory");
        let store = LayoutStore::at(directory.clone());
        let identity = digest('a');
        let path = directory.join(format!("{identity}.width"));
        write(&path, b"not-a-width").expect("layout token");

        assert!(store.read_width(&identity).is_err());
        assert!(store.save_width(&identity, FailuresWidth::Wide).is_err());
        assert_eq!(read(&path).expect("unchanged"), b"not-a-width");
        let _ = remove_dir_all(directory);
    }

    #[test]
    fn an_oversized_or_non_regular_token_is_refused() {
        let directory = scratch("oversized");
        create_dir_all(&directory).expect("directory");
        let store = LayoutStore::at(directory.clone());
        let identity = digest('a');
        let path = directory.join(format!("{identity}.width"));
        write(&path, vec![b'x'; 17]).expect("oversized token");

        assert!(store.read_width(&identity).is_err());
        assert!(store.save_width(&identity, FailuresWidth::Wide).is_err());
        assert_eq!(read(&path).expect("unchanged").len(), 17);
        let _ = remove_dir_all(directory);
    }

    #[test]
    fn an_unsupported_identity_cannot_escape_the_layout_directory() {
        let directory = scratch("identity");
        create_dir_all(&directory).expect("directory");
        let store = LayoutStore::at(directory.clone());
        for identity in ["../escape", "host-default/../escape", ""] {
            assert!(store.read_width(identity).is_err(), "{identity:?}");
            assert!(
                store.save_width(identity, FailuresWidth::Wide).is_err(),
                "{identity:?}"
            );
        }
        assert!(!directory.join("escape.width").exists());
        let _ = remove_dir_all(directory);
    }

    #[test]
    fn the_declared_layout_digest_is_the_exact_stored_bytes() {
        let directory = scratch("declared");
        create_dir_all(&directory).expect("directory");
        let store = LayoutStore::at(directory.clone());
        let identity = digest('a');
        assert_eq!(
            store.declared_layout(&identity).expect("absent"),
            None,
            "an absent token declares nothing",
        );
        store.save_width(&identity, FailuresWidth::Wide).expect("save");
        let declared = store
            .declared_layout(&identity)
            .expect("declared")
            .expect("a saved token is a declaration");
        assert_eq!(
            declared.digest,
            siralos_core::identity::sha256_hex(b"wide"),
            "the digest covers exactly the stored bytes",
        );
        assert_eq!(declared.path, directory.join(format!("{identity}.width")),);
        // A byte the parser tolerates is still part of the binding: the
        // declaration is the file, not the parsed width.
        write(&declared.path, b"wide\n").expect("padded token");
        let padded = store
            .declared_layout(&identity)
            .expect("declared")
            .expect("still a regular token");
        assert_eq!(
            padded.digest,
            siralos_core::identity::sha256_hex(b"wide\n"),
        );
        assert_ne!(padded.digest, declared.digest);
        // A token this build does not understand is refused, never bound.
        write(&declared.path, b"gigantic").expect("unsupported token");
        assert!(store.declared_layout(&identity).is_err());
        let _ = remove_dir_all(directory);
    }

    #[test]
    fn an_unsupported_identity_cannot_be_declared() {
        let directory = scratch("declared-identity");
        create_dir_all(&directory).expect("directory");
        let store = LayoutStore::at(directory.clone());
        assert!(store.declared_layout("../escape").is_err());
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
