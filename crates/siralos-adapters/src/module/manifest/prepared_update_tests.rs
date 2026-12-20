use super::{SIRALOS_TOML_FILE_NAME, prepare_module_digest_update};
use siralos_core::identity::sha256_hex;
use std::fs;
use std::path::{Path, PathBuf};

const ID: &str = "rust-outline";

fn scratch(label: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "siralos-record-update-{label}-{}-{}",
        std::process::id(),
        crate::test_support::unique()
    ));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).expect("scratch");
    path
}

fn digest(character: &str) -> String {
    character.repeat(64)
}

fn document() -> String {
    format!(
        "[note]\nplugins = [\"selected\"]\n\n[modules.{ID}]\npath = \"plugins/{ID}\"\ndigest = \"sha256:{}\"\n\n[modules.{ID}.build]\nrecipe = \"cargo-vendored/1\"\ntoolchain = \"1.97.1\"\ntarget = \"wasm32-wasip2\"\ninputs = [\n  {{ path = \"Cargo.toml\", digest = \"sha256:{}\" }},\n]\noutput = {{ path = \"plugins/{ID}/outline.wasm\", digest = \"sha256:{}\" }}\n\n[modules.other]\npath = \"plugins/other\"\ndigest = \"sha256:{}\"\n",
        digest("a"),
        digest("c"),
        digest("d"),
        digest("e"),
    )
}

fn seed(root: &Path) -> String {
    let text = document();
    fs::write(root.join(SIRALOS_TOML_FILE_NAME), &text).expect("record");
    text
}

#[test]
fn the_update_moves_only_the_target_digest_and_keeps_the_build() {
    let root = scratch("update");
    let source = seed(&root);
    let update = prepare_module_digest_update(
        &root,
        ID,
        &format!("sha256:{}", digest("b")),
    )
    .expect("prepared")
    .expect("an update");
    assert_eq!(update.expected_digest(), sha256_hex(source.as_bytes()));
    let text = std::str::from_utf8(update.bytes()).expect("utf-8");
    let parsed: toml::Value = toml::from_str(text).expect("toml");
    let pinned = format!("sha256:{}", digest("b"));
    assert_eq!(
        parsed["modules"][ID]["digest"].as_str(),
        Some(pinned.as_str())
    );
    let output = format!("sha256:{}", digest("d"));
    assert_eq!(
        parsed["modules"][ID]["build"]["output"]["digest"].as_str(),
        Some(output.as_str())
    );
    assert_eq!(
        parsed["modules"][ID]["build"]["inputs"][0]["path"].as_str(),
        Some("Cargo.toml")
    );
    assert_eq!(parsed["note"]["plugins"][0].as_str(), Some("selected"));
    let other = format!("sha256:{}", digest("e"));
    assert_eq!(
        parsed["modules"]["other"]["digest"].as_str(),
        Some(other.as_str())
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn an_equal_digest_produces_no_update() {
    let root = scratch("same");
    seed(&root);
    assert!(
        prepare_module_digest_update(
            &root,
            ID,
            &format!("sha256:{}", digest("a"))
        )
        .expect("prepared")
        .is_none()
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_missing_module_or_file_is_refused() {
    let root = scratch("missing");
    assert!(
        prepare_module_digest_update(
            &root,
            ID,
            &format!("sha256:{}", digest("b"))
        )
        .is_err()
    );
    seed(&root);
    assert!(
        prepare_module_digest_update(
            &root,
            "absent",
            &format!("sha256:{}", digest("b"))
        )
        .is_err()
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn an_invalid_digest_is_refused() {
    let root = scratch("invalid");
    seed(&root);
    assert!(
        prepare_module_digest_update(&root, ID, "sha256:not-hex").is_err()
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_digestless_record_is_not_an_update_target() {
    let root = scratch("digestless");
    let original = format!("[modules.{ID}]\npath = \"plugins/{ID}\"\n");
    fs::write(root.join(SIRALOS_TOML_FILE_NAME), &original).expect("record");

    let failure = prepare_module_digest_update(
        &root,
        ID,
        &format!("sha256:{}", digest("b")),
    )
    .expect_err("a digestless record is refused");

    match &failure {
        super::ModuleManifestFailure::RecordConflict(reason) => {
            assert!(reason.contains("digest"), "{reason}")
        }
        other => panic!("unexpected failure: {other:?}"),
    }
    assert_eq!(
        fs::read(root.join(SIRALOS_TOML_FILE_NAME)).expect("read"),
        original.as_bytes()
    );
    let _ = fs::remove_dir_all(root);
}
