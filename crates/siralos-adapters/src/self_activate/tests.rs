//! Focused refusal tests for retired legacy self-update entries.
//!
//! These tests use the real host seam on temporary directories only. They
//! prove that plain entries without a launcher journal are refused typed,
//! bounded, and path-free without creating or changing any state, and that a
//! retired `installation-<key>.json` file is never read, written, or deleted.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::effects::HostSeam;
use super::{
    ActivateRequest, RollbackRequest, SELF_ACTIVATE_INSTALLATION_UNMANAGED,
    SELF_ROLLBACK_INSTALLATION_UNMANAGED, activate, activated_executable_path,
    rollback,
};
use crate::self_build::MAX_SUMMARY_LINE_BYTES;

const MIGRATION: &str = "siralos self install --entry <path>";

fn scratch(label: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "siralos-self-activate-refusal-{label}-{}-{sequence}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch root");
    path
}

fn plain_entry(root: &Path) -> PathBuf {
    let install = root.join("install");
    std::fs::create_dir_all(&install).expect("install dir");
    let entry =
        install.join(format!("siralos{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(&entry, b"plain legacy entry bytes").expect("entry");
    entry
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn walk(
        root: &Path,
        current: &Path,
        entries: &mut BTreeMap<PathBuf, Option<Vec<u8>>>,
    ) {
        for entry in std::fs::read_dir(current).expect("read dir") {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            let relative =
                path.strip_prefix(root).expect("relative").to_path_buf();
            let metadata = std::fs::symlink_metadata(&path).expect("metadata");
            if metadata.is_dir() {
                entries.insert(relative, None);
                walk(root, &path, entries);
            } else {
                entries.insert(
                    relative,
                    Some(std::fs::read(&path).expect("file bytes")),
                );
            }
        }
    }
    let mut entries = BTreeMap::new();
    if root.exists() {
        walk(root, root, &mut entries);
    }
    entries
}

fn assert_refusal(
    root: &Path,
    entry: &Path,
    code: &str,
    detail: &str,
    summary: &str,
) {
    assert!(summary.contains(code), "{summary}");
    assert!(summary.contains(detail), "{summary}");
    assert!(summary.contains(MIGRATION), "{summary}");
    assert!(summary.len() <= MAX_SUMMARY_LINE_BYTES, "{}", summary.len());
    assert!(!summary.contains(['\n', '\r']), "{summary}");
    for path in [root, entry] {
        let text = path.to_string_lossy();
        assert!(!summary.contains(text.as_ref()), "{summary}");
    }
}

#[test]
fn plain_entry_activation_refuses_without_creating_state_or_staging_files() {
    let root = scratch("activate");
    let entry = plain_entry(&root);
    let before = snapshot(&root);
    let state = root.join("state");
    let failure = activate(
        &ActivateRequest::new(&entry, &state).with_run_id("run-unmanaged"),
        &HostSeam,
    )
    .expect_err("plain entry activation refused");
    assert_eq!(failure.code(), SELF_ACTIVATE_INSTALLATION_UNMANAGED);
    assert_eq!(
        failure.detail(),
        "the entry is not launcher-managed; migrate it once with `siralos self install --entry <path>`"
    );
    assert_refusal(
        &root,
        &entry,
        SELF_ACTIVATE_INSTALLATION_UNMANAGED,
        failure.detail(),
        &failure.summary_line(),
    );
    assert_eq!(snapshot(&root), before);
    assert!(!state.exists(), "activation wrote no state");
    assert_eq!(
        activated_executable_path(&state, &entry, &"a".repeat(64)),
        None,
        "an unmanaged entry is not a successful activation target"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn plain_entry_rollback_refuses_and_leaves_retired_records_untouched() {
    let root = scratch("rollback");
    let entry = plain_entry(&root);
    let state = root.join("state");
    let key = super::entry_key(&entry).expect("entry key");
    let retired = state.join("self").join(format!("installation-{key}.json"));
    std::fs::create_dir_all(retired.parent().expect("state dir"))
        .expect("state dir");
    std::fs::write(&retired, b"retired installation record sentinel")
        .expect("retired record");
    let old_rollback = entry.with_file_name(format!(
        "siralos{}.rollback-run-legacy",
        std::env::consts::EXE_SUFFIX
    ));
    std::fs::write(&old_rollback, b"old renamed-aside rollback bytes")
        .expect("old rollback file");
    let before = snapshot(&root);
    let failure = rollback(
        &RollbackRequest::new(&entry, &state).with_run_id("run-unmanaged"),
        &HostSeam,
    )
    .expect_err("plain entry rollback refused");
    assert_eq!(failure.code(), SELF_ROLLBACK_INSTALLATION_UNMANAGED);
    assert_eq!(
        failure.detail(),
        "the entry is not launcher-managed; migrate it once with `siralos self install --entry <path>`"
    );
    assert_refusal(
        &root,
        &entry,
        SELF_ROLLBACK_INSTALLATION_UNMANAGED,
        failure.detail(),
        &failure.summary_line(),
    );
    assert_eq!(snapshot(&root), before, "refusal changed nothing");
    assert_eq!(
        std::fs::read(&retired).expect("retired record"),
        b"retired installation record sentinel"
    );
    assert_eq!(
        std::fs::read(&old_rollback).expect("old rollback"),
        b"old renamed-aside rollback bytes"
    );
    assert!(!state.join("self").join("installations").exists());
    let _ = std::fs::remove_dir_all(&root);
}
