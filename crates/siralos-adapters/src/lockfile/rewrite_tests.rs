use std::fs;
use std::path::{Path, PathBuf};

use siralos_core::composition::lock::{
    LockBuildIdentity, LockBuildInput, LockHostIdentity, LockModuleIdentity,
    LockRenderer, WorkspaceLock, create_workspace_lock_v4,
};
use siralos_core::identity::sha256_hex;

use super::{
    LockVerification, load_workspace_lock, render_workspace_lock,
    rewrite_workspace_lock, verify_workspace_lock,
};

const INPUT: &[u8] = b"[package]\nname = \"demo\"\n";
const OUTPUT: &[u8] = b"installed component bytes";

fn workspace(label: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "siralos-lock-rewrite-{label}-{}-{}",
        std::process::id(),
        crate::test_support::unique()
    ));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).expect("workspace");
    path
}

fn host(renderer: LockRenderer) -> LockHostIdentity {
    LockHostIdentity {
        host_version: "0.0.0".to_owned(),
        renderer: Some(renderer),
        layout_digest: None,
        guidance_digest: None,
    }
}

fn identity(output_digest: &str) -> LockBuildIdentity {
    LockBuildIdentity {
        module_id: "rust-outline".to_owned(),
        recipe: "cargo-vendored/1".to_owned(),
        toolchain: "1.97.1".to_owned(),
        target: "wasm32-wasip2".to_owned(),
        inputs: vec![LockBuildInput {
            path: "Cargo.toml".to_owned(),
            digest: sha256_hex(INPUT),
        }],
        output_path: "plugins/rust-outline/outline.wasm".to_owned(),
        output_digest: output_digest.to_owned(),
    }
}

fn module(digest: &str) -> LockModuleIdentity {
    LockModuleIdentity {
        id: "rust-outline".to_owned(),
        path: "plugins/rust-outline".to_owned(),
        digest: digest.to_owned(),
    }
}

fn lock(digest: &str, renderer: LockRenderer) -> WorkspaceLock {
    let output = sha256_hex(OUTPUT);
    create_workspace_lock_v4(
        &[module(digest)],
        &[identity(&output)],
        &host(renderer),
    )
    .expect("lock")
}

fn seed(root: &Path, lock: &WorkspaceLock) -> Vec<u8> {
    let bytes = render_workspace_lock(lock).expect("bytes").into_bytes();
    fs::write(root.join("siralos.lock"), &bytes).expect("seed lock");
    bytes
}

fn seed_workspace(root: &Path) {
    fs::write(root.join("Cargo.toml"), INPUT).expect("input");
    fs::create_dir_all(root.join("plugins/rust-outline")).expect("module");
    fs::write(root.join("plugins/rust-outline/outline.wasm"), OUTPUT)
        .expect("output");
}

#[test]
fn a_rewrite_installs_the_identities_and_verifies_current() {
    let root = workspace("current");
    seed_workspace(&root);
    let observed = lock(&"a".repeat(64), LockRenderer::Tui);
    let bytes = seed(&root, &observed);
    let current = lock(&sha256_hex(OUTPUT), LockRenderer::Tui);
    rewrite_workspace_lock(&root, &observed, &sha256_hex(&bytes), &current)
        .expect("rewrite");
    let loaded = load_workspace_lock(&root).expect("load").expect("lock");
    assert_eq!(loaded, current);
    assert_eq!(
        verify_workspace_lock(&root, &current).expect("verify"),
        LockVerification::Current
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_changed_observed_digest_refuses_and_leaves_the_lock_unchanged() {
    let root = workspace("cas");
    seed_workspace(&root);
    let observed = lock(&"a".repeat(64), LockRenderer::Tui);
    let bytes = seed(&root, &observed);
    let current = lock(&sha256_hex(OUTPUT), LockRenderer::Tui);
    assert!(
        rewrite_workspace_lock(&root, &observed, &"0".repeat(64), &current)
            .is_err()
    );
    assert_eq!(fs::read(root.join("siralos.lock")).expect("lock"), bytes);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_changed_host_block_is_refused() {
    let root = workspace("host");
    seed_workspace(&root);
    let observed = lock(&"a".repeat(64), LockRenderer::Tui);
    let bytes = seed(&root, &observed);
    let current = lock(&sha256_hex(OUTPUT), LockRenderer::Desktop);
    assert!(
        rewrite_workspace_lock(
            &root,
            &observed,
            &sha256_hex(&bytes),
            &current
        )
        .is_err()
    );
    assert_eq!(fs::read(root.join("siralos.lock")).expect("lock"), bytes);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_build_that_does_not_match_the_workspace_is_refused() {
    let root = workspace("drift");
    let observed = lock(&"a".repeat(64), LockRenderer::Tui);
    let bytes = seed(&root, &observed);
    let current = lock(&sha256_hex(OUTPUT), LockRenderer::Tui);
    assert!(
        rewrite_workspace_lock(
            &root,
            &observed,
            &sha256_hex(&bytes),
            &current
        )
        .is_err()
    );
    assert_eq!(fs::read(root.join("siralos.lock")).expect("lock"), bytes);
    let _ = fs::remove_dir_all(root);
}
