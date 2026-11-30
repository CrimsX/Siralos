//! A synthetic published stage for the slice-S5 tests.
//!
//! The stage is built with the production stager from a tiny crate source, so
//! every side, manifest, and restored identity is the one the product writes.
//! The component bytes are deliberately not a component: plan derivation and
//! the child protocol are observed without compiling or launching a guest, and
//! the real artifact is exercised by the ignored end-to-end rows.

use std::fs;
use std::path::{Path, PathBuf};

use siralos_core::composition::lock::{
    LockBuildIdentity, LockHostIdentity, LockModuleIdentity, LockRenderer,
    create_workspace_lock_v4,
};
use siralos_core::identity::sha256_hex;

use crate::lockfile::render_workspace_lock;
use crate::module::RUST_OUTLINE_ABI;
use crate::recovery::stage::{StageRequest, stage};

/// The module id, path, and component file the synthetic stage installs.
pub const MODULE_ID: &str = "rust-outline";
pub const MODULE_PATH: &str = "plugins/rust-outline";
pub const COMPONENT_FILE: &str = "rust-outline.component.wasm";

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("fixture parent");
    }
    fs::write(path, bytes).expect("fixture file");
}

/// Build one synthetic stage and return its root.
///
/// The caller owns the returned stage directory; it lives under the system
/// temporary directory so no test writes inside the repository.
pub fn staged_outline(label: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!(
        "s5-{label}-{}-{}",
        std::process::id(),
        crate::test_support::unique()
    ));
    let _ = fs::remove_dir_all(&base);
    let workspace = base.join("ws");
    let source = base.join("crate");
    let stages = base.join("stages");
    fs::create_dir_all(&stages).expect("stage parent");
    write_file(
        &source.join("Cargo.toml"),
        b"[package]\nname = \"demo\"\nversion = \"0.0.0\"\n",
    );
    write_file(&source.join("src/lib.rs"), b"pub fn answer() -> u32 { 42 }\n");
    let component = b"synthetic outline component".to_vec();
    let component_digest = sha256_hex(&component);
    write_file(&workspace.join(MODULE_PATH).join(COMPONENT_FILE), &component);
    write_file(
        &workspace.join(MODULE_PATH).join("module-manifest.toml"),
        format!(
            "id = \"{MODULE_ID}\"\ndigest = \"{component_digest}\"\nabi = \"{RUST_OUTLINE_ABI}\"\ncomponent = \"{COMPONENT_FILE}\"\n"
        )
        .as_bytes(),
    );
    let mut declaration = format!(
        "[modules.{MODULE_ID}]\npath = \"{MODULE_PATH}\"\ndigest = \"sha256:{component_digest}\"\n\n[modules.{MODULE_ID}.build]\nrecipe = \"cargo-vendored/1\"\ntoolchain = \"1.97.1\"\ntarget = \"wasm32-wasip2\"\ninputs = [\n"
    );
    for path in ["Cargo.toml", "src/lib.rs"] {
        let digest = sha256_hex(&fs::read(source.join(path)).expect("input"));
        declaration.push_str(&format!(
            "  {{ path = \"{path}\", digest = \"sha256:{digest}\" }},\n"
        ));
    }
    declaration.push_str(format!(
        "]\noutput = {{ path = \"{MODULE_PATH}/outline.wasm\", digest = \"sha256:{}\" }}\n",
        "e".repeat(64)
    )
    .as_str());
    write_file(&workspace.join("siralos.toml"), declaration.as_bytes());
    let identity = LockBuildIdentity {
        module_id: MODULE_ID.to_owned(),
        recipe: "cargo-vendored/1".to_owned(),
        toolchain: "1.97.1".to_owned(),
        target: "wasm32-wasip2".to_owned(),
        inputs: ["Cargo.toml", "src/lib.rs"]
            .into_iter()
            .map(|path| siralos_core::composition::lock::LockBuildInput {
                path: path.to_owned(),
                digest: sha256_hex(
                    &fs::read(source.join(path)).expect("input"),
                ),
            })
            .collect(),
        output_path: format!("{MODULE_PATH}/outline.wasm"),
        output_digest: "e".repeat(64),
    };
    let lock = create_workspace_lock_v4(
        &[LockModuleIdentity {
            id: MODULE_ID.to_owned(),
            path: MODULE_PATH.to_owned(),
            digest: component_digest,
        }],
        &[identity],
        &LockHostIdentity {
            host_version: "0.0.0".to_owned(),
            renderer: Some(LockRenderer::Tui),
            layout_digest: None,
            guidance_digest: None,
        },
    )
    .expect("fixture lock");
    write_file(
        &workspace.join("siralos.lock"),
        render_workspace_lock(&lock).expect("lock bytes").as_bytes(),
    );
    let stage_root = stages.join("s5");
    stage(
        &StageRequest::new(&workspace, None, MODULE_ID, &stage_root)
            .with_source(&source),
    )
    .expect("the synthetic stage publishes");
    stage_root
}
